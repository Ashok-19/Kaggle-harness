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


def _champion_entry(task):
    return (_CFG.get("champions") or {}).get(task)


def champion_path(task, *parts):
    """Path inside the task champion's files (read-only, in the submission layout), e.g.
    hk.champion_path("invsqrt", "invsqrt.kmb") or hk.champion_path("dfthcsos", "dfthcsos").
    Locally and in build kernels (docs/champion-access.md). Raises RuntimeError with the reason
    when this run has no champion bytes for the task (the reference is champion, the licence
    keeps the bytes out, they are only on Kaggle, ...)."""
    c = _champion_entry(task)
    if not c:
        raise RuntimeError("no champion bytes for %r in this run (the reference may be champion: "
                           "use hk.comp_path('sample_submission', ...))" % task)
    if not c.get("dir"):
        raise RuntimeError("champion bytes for %r are not available here: %s" % (task, c.get("why") or "unknown reason"))
    d = c["dir"]
    if not _os.path.isabs(d) and "__file__" in globals():
        d = _os.path.join(_os.path.dirname(_os.path.abspath(__file__)), d)
    return _os.path.join(d, *parts)


def champion_info(task):
    """The task champion's public facts (sha256, costs, source, licence, files, solution), with
    available=True; or {"available": False, "why": ...}."""
    c = _champion_entry(task)
    if not c or not c.get("dir"):
        out = {"available": False, "why": (c or {}).get("why") or "no champion bytes for %r in this run" % task}
        if c and c.get("info"):
            out["info"] = _copy.deepcopy(c["info"])
        return out
    out = _copy.deepcopy(c.get("info") or {})
    out["available"] = True
    return out


def folds(df):
    """Fold index per row of `df` (numpy int array), looked up by id; -1 if the id has no fold
    (-2: a gap row the time split dropped). For random and stratified schemes; under a time or
    group scheme use `cv_splits`."""
    ids = df[ID_COL].astype(str).to_numpy()
    return np.array([_FOLDS.get(i, -1) for i in ids], dtype=int)


# The CV scheme the split was built with (docs/mechanics.md §3).
SCHEME = _SPLIT.get("scheme") or ("stratified" if TASK in ("binary", "multiclass") else "random")
TIME_COL = _SPLIT.get("time_col")
GROUP_COL = _SPLIT.get("group_col")


def cv_splits(df):
    """Train/validation positional index pairs for `df` under the competition's CV scheme.

    random / stratified / group: the split's folds (validation = fold k, train = the other folds).
    time / group_time: expanding windows over time blocks; train rows within the purge
    (max(gap, label horizon)) before each validation block are dropped. Rows without a fold
    (unknown ids, gap rows) are never used."""
    f = folds(df)
    ks = sorted(set(int(x) for x in f if x >= 0))
    out = []
    if SCHEME in ("time", "group_time"):
        keys = _SPLIT.get("keys") or {}
        t = np.array([keys.get(i) if keys.get(i) is not None else np.nan for i in df[ID_COL].astype(str)], dtype=float)
        purge = float(_SPLIT.get("purge") or 0.0)
        for k in ks:
            va = np.where(f == k)[0]
            if len(va) == 0:
                continue
            start = np.nanmin(t[va])
            tr = np.where((f >= 0) & (f != k) & (t < start - purge))[0]
            if len(tr) == 0:
                continue  # the first block only trains
            out.append((tr, va))
    else:
        for k in ks:
            va = np.where(f == k)[0]
            tr = np.where((f >= 0) & (f != k))[0]
            if len(va) and len(tr):
                out.append((tr, va))
    return out


# ---------------------------------------------------------------- devices (docs/mechanics.md §1)

def _nvidia_count():
    try:
        import subprocess
        out = subprocess.run(["nvidia-smi", "-L"], capture_output=True, text=True, timeout=10).stdout
        return sum(1 for line in out.splitlines() if line.startswith("GPU "))
    except Exception:
        return 0


def _device():
    # Local checks: HK_DEVICE=cuda (run_local, inside the jail; never training). Kernels: the config.
    want = (_os.environ.get("HK_DEVICE") if MODE == "local" else None) or _CFG.get("device") or "cpu"
    if want != "cuda":
        return "cpu", 0
    try:
        import importlib.util
        if importlib.util.find_spec("torch") is not None:
            import torch
            if torch.cuda.is_available():
                return "cuda", int(torch.cuda.device_count())
    except Exception:
        pass
    n = _nvidia_count()
    return ("cuda", n) if n else ("cpu", 0)


DEVICE, N_GPU = _device()


class _Amp:
    """fp16 autocast plus a gradient scaler; a no-op on CPU.

        amp = hk.amp()
        with amp.autocast():
            loss = model(x)
        amp.step(loss, optimizer)   # backward, unscale, step, update
    """

    def __init__(self, enabled=True):
        import torch
        self._torch = torch
        self.enabled = bool(enabled) and DEVICE == "cuda"
        try:
            self.scaler = torch.amp.GradScaler("cuda", enabled=self.enabled)
        except Exception:
            self.scaler = torch.cuda.amp.GradScaler(enabled=self.enabled)

    def autocast(self):
        return self._torch.autocast(device_type="cuda" if self.enabled else "cpu", dtype=self._torch.float16, enabled=self.enabled)

    def step(self, loss, optimizer):
        self.scaler.scale(loss).backward()
        self.scaler.step(optimizer)
        self.scaler.update()
        optimizer.zero_grad(set_to_none=True)


def amp(enabled=True):
    return _Amp(enabled)


def device_for(k):
    """Device of fold/worker k: GPU k % N_GPU on a multi-GPU kernel, else DEVICE."""
    if DEVICE == "cuda" and N_GPU > 1:
        return "cuda:%d" % (k % N_GPU)
    return DEVICE


def parallel_folds(fn, splits):
    """Run fn(k, train_idx, val_idx, device) for every split; fold k runs on GPU k % 2 on a T4x2
    kernel (two folds at a time, in threads), sequentially otherwise. Results in fold order."""
    splits = list(splits)
    if DEVICE == "cuda" and N_GPU > 1:
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=N_GPU) as ex:
            futs = [ex.submit(fn, k, tr, va, device_for(k)) for k, (tr, va) in enumerate(splits)]
            return [f.result() for f in futs]
    return [fn(k, tr, va, device_for(k)) for k, (tr, va) in enumerate(splits)]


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
    """Seconds left in the run budget: 0.85 x the kernel timeout minus the predict time, so
    training that stops on this still has time to predict."""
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
