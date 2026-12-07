"""hk score cell. Runs inside the kernel, after the agent solution has been loaded.

The kernel script execs this source BEFORE the agent code (so config and library
references are captured first) and calls `main(solution, load_error)` afterwards.
It reloads the data from disk, implements its own metrics, and prints one HK_RESULT line.

docs/mechanics.md: it times fit and predict separately, records peak RAM and VRAM, drops the
split's gap rows (fold -2) from training, smoke-subsamples by the split's structure (time runs,
whole groups), and in code competitions and under time schemes `fit()` sees only the holdout's
unlabeled features (no test rows). In code competitions the full run saves the model (`hk_model/`:
the solution's `save(model, dir)` or joblib, plus a manifest of hashes, pip freeze and the kit
hash) so the package kernel can attach it.
"""
import copy
import hashlib
import json
import os
import subprocess
import sys
import threading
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


_SPLIT = _split()
_HOLDOUT = set(str(i) for i in _SPLIT["holdout_ids"])
_DROPPED = set(k for k, v in _SPLIT.get("folds", {}).items() if int(v) == -2)


class _Peak:
    """Peak RAM (ru_maxrss) and peak VRAM (nvidia-smi samples, or torch's allocator)."""

    def __init__(self):
        self.vram_mb = None
        self._stop = False
        self._t = None
        if _CFG.get("device") == "cuda":
            self._t = threading.Thread(target=self._poll, daemon=True)
            self._t.start()

    def _poll(self):
        while not self._stop:
            try:
                out = subprocess.run(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
                                     capture_output=True, text=True, timeout=10).stdout
                v = sum(float(x) for x in out.split() if x.strip())
                self.vram_mb = max(self.vram_mb or 0.0, v)
            except Exception:
                return
            time.sleep(2)

    def result(self):
        self._stop = True
        try:
            import resource
            ram = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0
            ram += resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / 1024.0
        except Exception:
            ram = None
        v = self.vram_mb
        if "torch" in sys.modules:
            try:
                import torch
                if torch.cuda.is_available():
                    tv = sum(torch.cuda.max_memory_reserved(i) for i in range(torch.cuda.device_count())) / 2**20
                    v = max(v or 0.0, tv)
            except Exception:
                pass
        return (round(ram, 1) if ram else None), (round(v, 1) if v else None)


def _save_model(sol, model, work, res):
    """hk_model/: the solution's save(model, dir) or joblib, plus manifest.json."""
    d = os.path.join(work, "hk_model")
    os.makedirs(d, exist_ok=True)
    if callable(getattr(sol, "save", None)):
        sol.save(model, d)
        how = "solution.save"
    else:
        import joblib
        joblib.dump(model, os.path.join(d, "model.joblib"))
        how = "joblib"
    files = {}
    for root, _dirs, fs in os.walk(d):
        for f in sorted(fs):
            p = os.path.join(root, f)
            rel = os.path.relpath(p, d)
            if rel == "manifest.json":
                continue
            h = hashlib.sha256()
            with open(p, "rb") as fh:
                for chunk in iter(lambda: fh.read(1 << 20), b""):
                    h.update(chunk)
            files[rel] = {"sha256": h.hexdigest(), "bytes": os.path.getsize(p)}
    try:
        freeze = subprocess.run([sys.executable, "-m", "pip", "freeze"], capture_output=True, text=True, timeout=120).stdout.splitlines()
    except Exception:
        freeze = []
    man = {"exp": _CFG["exp"], "kit_sha": _CFG.get("kit_sha"), "saved_by": how, "files": files,
           "pip_freeze": freeze, "python": sys.version.split()[0], "device": _CFG.get("device", "cpu")}
    man["model_sha"] = hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()
    with open(os.path.join(d, "manifest.json"), "w") as f:
        json.dump(man, f)
    res["model_sha"] = man["model_sha"]
    res["model_bytes"] = sum(v["bytes"] for v in files.values())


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


def _validate_proba(p, n, name, classes, multi):
    """predict_proba() output as floats: multiclass (n, n_classes) in the kit's class order;
    binary (n,) or (n, 2), returned as (n,) P(positive), the positive class being the larger
    label (classes[-1], as the binary metrics take it). Probabilities in [0, 1], finite."""
    if isinstance(p, (pd.DataFrame, pd.Series)):
        p = p.to_numpy()
    p = np.asarray(p)
    if p.dtype.kind not in "biuf":
        raise ValueError("%s predict_proba is not numeric (dtype %s)" % (name, p.dtype))
    p = p.astype(float)
    if multi:
        want = (n, len(classes))
        if p.shape != want:
            raise ValueError("%s predict_proba has shape %s, expected %s (one column per class, in hk.classes() order)" % (name, p.shape, want))
    else:
        if p.ndim == 2 and p.shape == (n, 2):
            p = p[:, 1]
        elif p.ndim == 2 and p.shape == (n, 1):
            p = p[:, 0]
        if p.shape != (n,):
            raise ValueError("%s predict_proba has shape %s, expected (%d,) or (%d, 2) for a binary target" % (name, p.shape, n, n))
    if not np.all(np.isfinite(p)):
        raise ValueError("%s predict_proba contains NaN or inf" % name)
    if p.min() < 0 or p.max() > 1:
        raise ValueError("%s predict_proba outside [0, 1]" % name)
    return p


def _write_proba(sol, model, res, work, x_hold, hold, x_test, test, classes, batch, tkey, smoke):
    """The optional predict_proba() (wave-2 E1): accuracy/F1 blends need probabilities, which
    the harness blends and thresholds itself. Writes hk_holdout_proba.csv (every holdout row,
    vault and canary included) and, in full runs, hk_test_proba.csv. A failure is recorded in
    res["proba_error"] and never fails the run: predict() alone is scored."""
    if _CFG["metric"] not in _LABEL_METRICS or not callable(getattr(sol, "predict_proba", None)):
        return
    idc, targets = _CFG["id_col"], _CFG["target_cols"]
    outs = [os.path.join(work, "hk_holdout_proba.csv"), os.path.join(work, "hk_test_proba.csv")]
    try:
        if len(targets) != 1 or classes is None:
            raise ValueError("predict_proba needs one classification target")
        multi = _CFG["task"] == "multiclass"
        if not multi and len(classes) != 2:
            raise ValueError("binary predict_proba needs 2 classes, the data has %d" % len(classes))
        cols = [str(c) for c in classes] if multi else [targets[0]]
        t0 = time.time()
        ph = _validate_proba(_predict_batched(sol, model, x_hold, batch, tkey, fn=sol.predict_proba), len(x_hold), "holdout", classes, multi)
        _pred_frame(hold[idc].to_numpy(), ph, cols).to_csv(outs[0], index=False)
        if not smoke:
            pt = _validate_proba(sol.predict_proba(model, x_test.copy()), len(x_test), "test", classes, multi)
            _pred_frame(test[idc].to_numpy(), pt, cols).to_csv(outs[1], index=False)
        res["proba_s"] = round(time.time() - t0, 2)
    except Exception:
        res["proba_error"] = traceback.format_exc()[-1500:]
        for o in outs:
            if os.path.exists(o):
                os.remove(o)


def _pred_frame(ids, pred, cols):
    df = pd.DataFrame({_CFG["id_col"]: ids})
    pred = np.asarray(pred)
    if pred.ndim == 1:
        df[cols[0]] = pred
    else:
        for j, c in enumerate(cols):
            df[c] = pred[:, j]
    return df


def _read(p):
    if p.endswith(".parquet"):
        return pd.read_parquet(p)
    return pd.read_csv(p)


def _is_time():
    return str(_SPLIT.get("scheme") or "") in ("time", "group_time")


def _time_key(df):
    """Numeric time per row: the split's per-id keys, else the time column (datetimes in
    seconds since the epoch). None when neither is there."""
    idc = _CFG["id_col"]
    keys = _SPLIT.get("keys")
    if keys and idc in df.columns:
        k = df[idc].astype(str).map(keys)
        if k.notna().all():
            return k.astype(float).to_numpy()
    tcol = _SPLIT.get("time_col")
    if tcol and tcol in df.columns:
        s = df[tcol]
        if s.dtype.kind in "iuf":
            return s.astype(float).to_numpy()
        t = pd.to_datetime(s, errors="coerce")
        if getattr(t.dt, "tz", None) is not None:
            t = t.dt.tz_convert(None)
        return (t - pd.Timestamp("1970-01-01")).dt.total_seconds().to_numpy(dtype=float)
    return None


def _smoke_rows(df, n, seed, side):
    """A smoke subsample that keeps the split's structure. Time schemes: a contiguous run in
    time, the latest rows ("tail", the fit side next to the holdout) or the earliest ("head",
    holdout and test). Group schemes: whole groups, shuffled, until n rows. Otherwise n random
    rows."""
    if len(df) <= n:
        return df.reset_index(drop=True)
    scheme = str(_SPLIT.get("scheme") or "")
    if _is_time():
        t = _time_key(df)
        if t is not None:
            t = np.where(np.isnan(t), -np.inf if side == "tail" else np.inf, t)
            folds = _SPLIT.get("folds") or {}
            if side == "tail" and folds and _CFG.get("id_col") in df.columns:
                # Fit side: the latest rows of every fold block, so the expanding-window CV
                # (hk.cv_splits) still has each block (a plain tail keeps only the last one).
                f = np.array([int(folds.get(str(i), -1)) for i in df[_CFG["id_col"]].astype(str)])
                ks = sorted(set(int(k) for k in f if k >= 0))
                if len(ks) >= 2:
                    per = max(1, n // len(ks))
                    keep = []
                    for k in ks:
                        ix = np.where(f == k)[0]
                        keep.extend(ix[np.argsort(t[ix], kind="stable")][-per:])
                    return df.iloc[np.sort(np.array(keep))].reset_index(drop=True)
            order = np.argsort(t, kind="stable")
            ix = order[-n:] if side == "tail" else order[:n]
            return df.iloc[np.sort(ix)].reset_index(drop=True)
    gcol = _SPLIT.get("group_col")
    if scheme in ("group", "stratified_group", "group_time") and gcol and gcol in df.columns:
        g = df[gcol].astype(str)
        sizes = g.value_counts()
        groups = list(sizes.index)
        order = np.random.RandomState(seed).permutation(len(groups))
        take, tot = set(), 0
        for j in order:
            if tot >= n:
                break
            take.add(groups[j])
            tot += int(sizes[groups[j]])
        return df[g.isin(take).to_numpy()].reset_index(drop=True)
    return df.sample(n=n, random_state=seed).reset_index(drop=True)


def _predict_batched(sol, model, x, batch, order_key, fn=None):
    """Gateway competitions: predict in time order, in batches the size of the gateway's."""
    fn = fn or sol.predict
    if not batch or batch <= 0:
        return fn(model, x.copy())
    order = np.argsort(order_key, kind="stable") if order_key is not None else np.arange(len(x))
    parts = []
    for s in range(0, len(order), int(batch)):
        ix = order[s:s + int(batch)]
        p = fn(model, x.iloc[ix].reset_index(drop=True).copy())
        if isinstance(p, (pd.DataFrame, pd.Series)):
            p = p.to_numpy()
        parts.append(np.asarray(p))
    stacked = np.concatenate(parts, axis=0)
    out = np.empty_like(stacked)
    out[order] = stacked
    return out


def _run(sol, res):
    cfg = _CFG
    root = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
    work = os.environ.get("HK_WORK_DIR", "/kaggle/working")
    os.makedirs(work, exist_ok=True)
    smoke = cfg["mode"] == "smoke"
    code = bool(cfg.get("code_competition"))
    idc, targets, seed = cfg["id_col"], cfg["target_cols"], int(cfg["seed"])

    # Endgame refit (docs/mechanics.md §6): trained on fit + open holdout (the refit data
    # kernel's hk_data_refit.parquet); it predicts only the sealed vault rows (features without
    # labels) and test. No vault label is on this machine; the harness scores the vault.
    refit = cfg["mode"] == "refit"
    isolated = bool(cfg.get("isolated")) or refit
    if refit:
        d = _find_dir(root, "hk_data_refit.parquet", "hk_data_vault_x.parquet")
        with open(os.path.join(d, "hk_data_meta.json")) as f:
            dmeta = json.load(f)
        if dmeta.get("mode") != "refit":
            raise ValueError("refit kernel attached a data kernel of mode %r" % dmeta.get("mode"))
        fit_df = pd.read_parquet(os.path.join(d, "hk_data_refit.parquet"))
        hold = pd.read_parquet(os.path.join(d, "hk_data_vault_x.parquet"))
        test = pd.read_parquet(os.path.join(d, "hk_data_test.parquet"))
        res["n_dropped_gap"] = int(dmeta.get("n_dropped", 0))
        res["n_refit_added"] = int(dmeta.get("n_added", 0))
        classes = dmeta.get("classes") if cfg["task"] != "regression" else None
    elif isolated:
        # Label isolation: only the harness data kernel's output is attached (fit side,
        # holdout features without targets, test). No holdout label is on this machine; the
        # harness scores the holdout predictions locally.
        d = _find_dir(root, "hk_data_fit.parquet", "hk_data_holdout_x.parquet")
        with open(os.path.join(d, "hk_data_meta.json")) as f:
            dmeta = json.load(f)
        fit_df = pd.read_parquet(os.path.join(d, "hk_data_fit.parquet"))
        hold = pd.read_parquet(os.path.join(d, "hk_data_holdout_x.parquet"))
        test = pd.read_parquet(os.path.join(d, "hk_data_test.parquet"))
        res["n_dropped_gap"] = int(dmeta.get("n_dropped", 0))
        classes = dmeta.get("classes") if cfg["task"] != "regression" else None
    else:
        d = _find_dir(root, cfg["train_file"], cfg["test_file"])
        train = _read(os.path.join(d, cfg["train_file"]))
        test = _read(os.path.join(d, cfg["test_file"]))
        ids = train[idc].astype(str)
        hmask = ids.isin(_HOLDOUT).to_numpy()
        dmask = ids.isin(_DROPPED).to_numpy() & ~hmask
        res["n_dropped_gap"] = int(dmask.sum())
        fit_df = train[~hmask & ~dmask].reset_index(drop=True)
        hold = train[hmask].reset_index(drop=True)
        classes = sorted(np.unique(train[targets[0]].to_numpy()).tolist()) if cfg["task"] != "regression" else None
    if len(hold) == 0:
        raise ValueError("no holdout rows found in train; split does not match data")
    if smoke:
        # Same structure as the split: under a time scheme the fit side keeps its latest rows
        # and the holdout and test their earliest (contiguous runs, so lags still line up);
        # under a group scheme whole groups; otherwise random rows.
        fit_df = _smoke_rows(fit_df, int(cfg["smoke_rows"]), seed, "tail")
        hold = _smoke_rows(hold, 300, seed, "head")
        test = _smoke_rows(test, 200, seed, "head")

    # The feature view (docs/ontology.md): excluded columns are dropped everywhere before the
    # solution runs, and the holdout stands in for test with exactly test's feature columns.
    # Train-only columns stay in the fit frame, where they can serve as auxiliary targets.
    excl = [c for c in cfg.get("exclude_features") or [] if c != idc and c not in targets]
    fit_df = fit_df.drop(columns=[c for c in excl if c in fit_df.columns])
    x_test = test.drop(columns=[c for c in targets + excl if c in test.columns])
    hcols = [c for c in x_test.columns if c in hold.columns]
    if idc in hold.columns and idc not in hcols:
        hcols = [idc] + hcols
    x_hold = hold[hcols]
    res["holdout_cols_dropped"] = sorted(c for c in hold.columns if c not in hcols and c not in targets)
    # Code competitions: the hidden test isn't there at fit time, so fit() sees only the
    # holdout's unlabeled features; anything that uses test rows belongs in predict(). Time
    # schemes likewise: test lies after the holdout, so its rows in fit() would hand the model
    # the holdout's future and make the holdout easier than test.
    unlabeled = x_hold if (code or _is_time()) else pd.concat([x_hold, x_test], ignore_index=True)

    t0 = time.time()
    model = sol.fit(fit_df.copy(), unlabeled.copy())
    res["fit_s"] = round(time.time() - t0, 2)
    multi_proba = cfg["task"] == "multiclass" and cfg["metric"] == "logloss"
    batch = cfg.get("batch_rows")
    tkey = None
    keys = _SPLIT.get("keys")
    if batch and keys:
        tkey = np.array([keys.get(str(i)) if keys.get(str(i)) is not None else np.inf for i in x_hold[idc]], dtype=float)
    # The test pass runs first (see kit/adapter_jobs.py): running out of time or a warm-up then
    # lands on the holdout, which is scored, never on the submission alone.
    t1 = time.time()
    p_test = _validate(sol.predict(model, x_test.copy()), len(x_test), "test", classes, multi_proba)
    res["predict_test_s"] = round(time.time() - t1, 2)
    t2 = time.time()
    p_hold = _validate(_predict_batched(sol, model, x_hold, batch, tkey), len(x_hold), "holdout", classes, multi_proba)
    res["predict_holdout_s"] = round(time.time() - t2, 2)
    res["predict_s"] = round(time.time() - t1, 2)
    # Time-keyed batches call predict once per batch: their per-row time isn't comparable.
    res["predict_holdout_batched"] = tkey is not None
    _write_proba(sol, model, res, work, x_hold, hold, x_test, test, classes, batch, tkey, smoke)
    if cfg.get("save_model") and not smoke:
        _save_model(sol, model, work, res)

    s = None
    if not isolated:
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
        sample = pd.read_csv(os.path.join(d, os.path.basename(cfg["sample_submission"]) if isolated else cfg["sample_submission"]))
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
           "runtime_s": None, "kit_sha": _CFG.get("kit_sha"), "device": _CFG.get("device", "cpu"),
           "time_budget_s": _CFG.get("time_budget_s")}
    peak = _Peak()
    try:
        if load_error:
            res["error"] = ("solution failed to load:\n" + load_error)[-3000:]
        else:
            _run(sol, res)
            res["ok"] = True
            # hk.freeze values: recorded by a full run, used by a refit (docs/mechanics.md §6).
            fz = getattr(sys.modules.get("hk"), "_FROZEN", None)
            if fz:
                res["frozen"] = dict(fz)
    except BaseException:
        res["error"] = traceback.format_exc()[-3000:]
        res["holdout_score"] = res["pred_hash"] = None
    res["runtime_s"] = round(time.time() - _T0, 2)
    res["peak_ram_mb"], res["peak_vram_mb"] = peak.result()
    print("\nHK_RESULT " + json.dumps(res), flush=True)
