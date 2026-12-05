"""hk split job: builds the holdout and folds. Harness-owned kernel, CPU only.

The kernel script defines HK_CONFIG before this source. Outputs go to HK_WORK_DIR.

Schemes (docs/mechanics.md §3): random, stratified, group, stratified_group, time, group_time.
- time: the holdout is the last stretch of train, as long as the test span and at least 10% of
  rows; train rows inside the measured train->test gap before the cutoff are dropped (fold -2).
- group: whole groups are held out, in the unseen-group share of test (StratifiedGroupKFold for
  classification).
- group_time: one calendar cutoff for all series; series that appear only in test are mimicked by
  holding out that share of train series entirely.
- folds: expanding time windows (time schemes; `hk.cv_splits` purges max(gap, horizon) before
  each validation block), group folds, or (stratified) KFold.
The split also reports a mimic score: how well a GBDT separates the holdout from test (AUC), next
to a random holdout of the same size.
"""
import json
import os

import numpy as np
import pandas as pd
from sklearn.model_selection import (GroupKFold, KFold, StratifiedGroupKFold, StratifiedKFold,
                                     train_test_split)

cfg = globals().get("HK_CONFIG")
if cfg is None:
    with open(os.environ["HK_CONFIG_FILE"]) as _f:
        cfg = json.load(_f)

ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
CV = cfg.get("cv") or {}
MAX_ADV_ROWS = 200000


def find_dir():
    best = None
    for d, _dirs, files in os.walk(ROOT):
        if cfg["train_file"] in files:
            if cfg["test_file"] in files:
                return d
            best = best or d
    if best is None:
        raise FileNotFoundError("%s not found under %s" % (cfg["train_file"], ROOT))
    return best


def read_table(p):
    if p.endswith(".parquet"):
        return pd.read_parquet(p)
    return pd.read_csv(p, low_memory=False)


def can_stratify(y):
    vc = pd.Series(y).value_counts()
    return len(vc) > 1 and vc.min() >= 2


def time_key(s):
    """Numeric time key: numbers as they are, datetimes in seconds since the epoch."""
    if s.dtype.kind in "iuf":
        return s.astype(float).to_numpy()
    t = pd.to_datetime(s, errors="coerce")
    if getattr(t.dt, "tz", None) is not None:
        t = t.dt.tz_convert(None)
    # Seconds since the epoch, whatever the datetime resolution (ns, us, s).
    return (t - pd.Timestamp("1970-01-01")).dt.total_seconds().to_numpy(dtype=float)


MAX_MODEL_COLS = 200
IMP_COLS = 60


def _enc1(s):
    if s.dtype.kind in "iufb":
        return s.astype(float).to_numpy()
    t = s.astype(str)
    return t.map(t.value_counts()).to_numpy().astype(float)


def encode(df, drop, max_cols=MAX_MODEL_COLS):
    X = df.drop(columns=[c for c in drop if c in df.columns])
    cols = list(X.columns)[:max_cols]
    return pd.DataFrame({c: _enc1(X[c]) for c in cols})


def rank_columns(df, y, seed, n_rows=20000):
    """Every column, most separating first: |AUC - 0.5| of the encoded column alone against `y`,
    on a row sample. Cheap (one rank per column), so no column is skipped for its position."""
    rng = np.random.RandomState(seed)
    idx = rng.choice(len(df), min(n_rows, len(df)), replace=False) if len(df) > n_rows else np.arange(len(df))
    ys = np.asarray(y)[idx]
    n1 = float(ys.sum())
    n0 = float(len(ys) - n1)
    scores = []
    for c in df.columns:
        v = _enc1(df[c].iloc[idx])
        if n1 == 0 or n0 == 0 or not np.isfinite(v).any():
            scores.append((c, 0.0))
            continue
        v = np.where(np.isfinite(v), v, np.nanmin(v[np.isfinite(v)]) - 1.0)
        r = pd.Series(v).rank().to_numpy()
        auc = (r[ys == 1].sum() - n1 * (n1 + 1) / 2.0) / (n1 * n0)
        scores.append((c, abs(auc - 0.5)))
    return [c for c, _ in sorted(scores, key=lambda x: -x[1])]


def adv_auc(a, b, drop, seed):
    """5-fold AUC of a GBDT separating rows of a (label 0) from rows of b (label 1)."""
    from sklearn.ensemble import HistGradientBoostingClassifier
    from sklearn.metrics import roc_auc_score
    rng = np.random.RandomState(seed)
    if len(a) + len(b) > MAX_ADV_ROWS:
        fa = MAX_ADV_ROWS * len(a) // (len(a) + len(b))
        a = a.iloc[rng.choice(len(a), max(fa, 1), replace=False)]
        b = b.iloc[rng.choice(len(b), max(MAX_ADV_ROWS - fa, 1), replace=False)]
    cols = [c for c in a.columns if c in b.columns and c not in drop]
    both = pd.concat([a[cols], b[cols]], ignore_index=True)
    y = np.r_[np.zeros(len(a)), np.ones(len(b))]
    if len(cols) == 0 or min(len(a), len(b)) < 10:
        return None, []
    # Every column is ranked by a cheap univariate check; the model and the permutation
    # importance take the strongest, whatever their position in the file.
    ranked = rank_columns(both, y, seed)
    X = encode(both[ranked], [])
    oof = np.zeros(len(y))
    imp = np.zeros(len(X.columns))
    for tr, va in StratifiedKFold(5, shuffle=True, random_state=seed).split(X, y):
        m = HistGradientBoostingClassifier(max_iter=100, random_state=seed)
        m.fit(X.iloc[tr], y[tr])
        oof[va] = m.predict_proba(X.iloc[va])[:, 1]
    # Importance: drop in AUC when a column is permuted (one pass, on a 20k sample), for the
    # IMP_COLS columns the prefilter ranks highest.
    base = roc_auc_score(y, oof)
    m = HistGradientBoostingClassifier(max_iter=100, random_state=seed).fit(X, y)
    idx = rng.choice(len(y), min(20000, len(y)), replace=False)
    Xs, ys = X.iloc[idx].copy(), y[idx]
    p0 = roc_auc_score(ys, m.predict_proba(Xs)[:, 1])
    for j, c in enumerate(X.columns[:IMP_COLS]):
        keep = Xs[c].to_numpy().copy()
        Xs[c] = rng.permutation(keep)
        imp[j] = max(p0 - roc_auc_score(ys, m.predict_proba(Xs)[:, 1]), 0.0)
        Xs[c] = keep
    tot = imp.sum() or 1.0
    top = sorted(((str(c), float(v / tot)) for c, v in zip(X.columns, imp) if v > 0), key=lambda x: -x[1])[:8]
    return float(base), top


PROFILE_COLS = 80


def name_prefix(c):
    """The name's head: up to the first separator or digit run ('sensor_17' -> 'sensor_')."""
    c = str(c)
    for i, ch in enumerate(c):
        if ch in "_-. " or ch.isdigit():
            return c[:i + 1] if ch in "_-. " else (c[:i] or c)
    return c


def columns_more(train, cols):
    """Columns past the first PROFILE_COLS, summarised instead of dropped: dtype counts, the 20
    highest-nunique names and a name-prefix histogram (top 15)."""
    if not cols:
        return {"n": 0}
    kinds, pref, nun = {}, {}, []
    for c in cols:
        k = str(train[c].dtype)
        kinds[k] = kinds.get(k, 0) + 1
        p = name_prefix(c)
        pref[p] = pref.get(p, 0) + 1
        nun.append((int(train[c].nunique()), str(c)))
    nun.sort(key=lambda x: (-x[0], x[1]))
    top_pref = dict(sorted(pref.items(), key=lambda x: (-x[1], x[0]))[:15])
    return {"n": len(cols), "dtype_counts": kinds, "top_nunique": [c for _, c in nun[:20]], "prefixes": top_pref}


def list_files(d, cap=50):
    """The competition's input files (relative to the data dir), largest first."""
    out = []
    for base, _dirs, files in os.walk(d):
        for f in files:
            p = os.path.join(base, f)
            try:
                out.append({"name": os.path.relpath(p, d), "bytes": int(os.path.getsize(p))})
            except OSError:
                pass
    out.sort(key=lambda x: (-x["bytes"], x["name"]))
    return out[:cap]


def profile(train, test, targets):
    idc = cfg["id_col"]
    kinds = {}
    for c in train.columns:
        k = str(train[c].dtype)
        kinds[k] = kinds.get(k, 0) + 1
    nulls = train.isna().sum()
    nulls = nulls[nulls > 0].sort_values(ascending=False).head(30)
    cols = [{"name": str(c), "dtype": str(train[c].dtype), "nunique": int(train[c].nunique())}
            for c in list(train.columns)[:PROFILE_COLS]]
    tdist = {}
    for t in targets[:5]:
        if cfg["task"] == "regression":
            tdist[t] = {k: float(v) for k, v in train[t].describe().items()}
        else:
            tdist[t] = {str(k): int(v) for k, v in train[t].value_counts().head(20).items()}
    return {"n_train": int(len(train)), "n_test": int(len(test)), "n_cols": int(train.shape[1]),
            "id_col": idc, "dtype_counts": kinds, "columns": cols, "target_distribution": tdist,
            "columns_more": columns_more(train, list(train.columns)[PROFILE_COLS:]),
            "null_counts_train": {str(k): int(v) for k, v in nulls.items()},
            "null_counts_test": {str(k): int(v) for k, v in
                                 test.isna().sum()[lambda s: s > 0].sort_values(ascending=False).head(30).items()},
            "test_cols_missing_vs_train": [c for c in train.columns if c not in test.columns and c not in targets]}


def holdout_random(train, y, classif, seed, frac):
    idx = np.arange(len(train))
    strat = y if classif and can_stratify(y) else None
    rest, hold = train_test_split(idx, test_size=frac, random_state=seed, shuffle=True, stratify=strat)
    return np.sort(hold)


def holdout_adversarial(train, test, drop, seed, frac):
    """The train rows that look most like test (option only; offered when AUC >= 0.7)."""
    from sklearn.ensemble import HistGradientBoostingClassifier
    cols = [c for c in train.columns if c in test.columns and c not in drop]
    both = pd.concat([train[cols], test[cols]], ignore_index=True)
    lab = np.r_[np.zeros(len(train)), np.ones(len(test))]
    X = encode(both[rank_columns(both, lab, seed)], [])
    p = np.zeros(len(train))
    tr_idx = np.arange(len(train))
    for k, (a, b) in enumerate(KFold(5, shuffle=True, random_state=seed).split(tr_idx)):
        fit_rows = np.r_[a, len(train) + np.arange(len(test))]
        m = HistGradientBoostingClassifier(max_iter=100, random_state=seed).fit(X.iloc[fit_rows], lab[fit_rows])
        p[b] = m.predict_proba(X.iloc[b])[:, 1]
    n = max(int(round(frac * len(train))), 1)
    return np.sort(np.argsort(-p)[:n])


def main():
    os.makedirs(WORK, exist_ok=True)
    d = find_dir()
    train = read_table(os.path.join(d, cfg["train_file"]))
    test = read_table(os.path.join(d, cfg["test_file"]))
    idc, targets, seed = cfg["id_col"], cfg["target_cols"], int(cfg["seed"])
    classif = cfg["task"] in ("binary", "multiclass")
    y = train[targets[0]].to_numpy()
    scheme = CV.get("scheme") or ("stratified" if classif else "random")
    tcol, gcol = CV.get("time_col"), CV.get("group_col")
    frac = float(cfg["holdout_frac"])
    k = int(cfg["n_folds"])
    info = {"scheme": scheme, "time_col": tcol, "group_col": gcol}
    n = len(train)
    fold_of_all = np.zeros(n, dtype=int)  # -1 holdout, -2 dropped gap rows
    t_tr = time_key(train[tcol]) if tcol else None
    g_tr = train[gcol].astype(str).to_numpy() if gcol else None

    if scheme in ("time", "group_time"):
        if t_tr is None or np.isnan(t_tr).all():
            raise ValueError("time scheme needs a parseable time column %r" % tcol)
        t_te = time_key(test[tcol]) if tcol in test.columns else np.array([np.nan])
        tmax = np.nanmax(t_tr)
        span = float(np.nanmax(t_te) - np.nanmin(t_te)) if not np.isnan(t_te).all() else 0.0
        gap_meas = float(max(np.nanmin(t_te) - tmax, 0.0)) if not np.isnan(t_te).all() else 0.0
        gap = float(CV["gap"]) if CV.get("gap") is not None else gap_meas
        horizon = float(CV.get("horizon") or 0.0)
        cutoff = min(tmax - span, float(np.nanquantile(t_tr, 0.9)))
        hold_mask = t_tr >= cutoff
        drop_mask = (t_tr >= cutoff - gap) & (t_tr < cutoff) if gap > 0 else np.zeros(n, bool)
        info.update({"test_span": span, "gap": gap, "gap_measured": gap_meas, "horizon": horizon, "cutoff": cutoff})
        if scheme == "group_time":
            g_te = test[gcol].astype(str) if gcol in test.columns else pd.Series([], dtype=str)
            seen = set(g_tr)
            unseen = float((~g_te.isin(seen)).mean()) if len(g_te) else 0.0
            share = float(CV["holdout_share"]) if CV.get("holdout_share") is not None else unseen
            info["unseen_series_share"] = unseen
            if share > 0:
                series = np.unique(g_tr)
                rng = np.random.RandomState(seed)
                held = set(rng.choice(series, max(int(round(share * len(series))), 1), replace=False))
                hold_mask = hold_mask | np.isin(g_tr, list(held))
                info["held_series"] = len(held)
        drop_mask &= ~hold_mask
        fold_of_all[drop_mask] = -2
        hold_idx = np.where(hold_mask)[0]
    elif scheme in ("group", "stratified_group"):
        if g_tr is None:
            raise ValueError("group scheme needs a group column")
        g_te = test[gcol].astype(str) if gcol in test.columns else pd.Series([], dtype=str)
        unseen = float((~g_te.isin(set(g_tr))).mean()) if len(g_te) else frac
        share = float(CV["holdout_share"]) if CV.get("holdout_share") is not None else unseen
        share = min(max(share if share > 0 else frac, 0.1), 0.5)
        info.update({"unseen_group_share": unseen, "holdout_share": share})
        ns = max(int(round(1.0 / share)), 2)
        if scheme == "stratified_group" and classif and can_stratify(y):
            sp = StratifiedGroupKFold(ns, shuffle=True, random_state=seed).split(train, y, g_tr)
        else:
            groups = np.unique(g_tr)
            rng = np.random.RandomState(seed)
            perm = {g: i % ns for i, g in enumerate(rng.permutation(groups))}
            gf = np.array([perm[g] for g in g_tr])
            sp = [(np.where(gf != 0)[0], np.where(gf == 0)[0])]
        _, hold_idx = next(iter(sp))
        hold_idx = np.sort(hold_idx)
    elif CV.get("adversarial"):
        hold_idx = holdout_adversarial(train, test, [idc] + list(targets), seed, frac)
        info["adversarial"] = True
    else:
        hold_idx = holdout_random(train, y, classif and scheme == "stratified", seed, frac)
    fold_of_all[hold_idx] = -1
    rest_idx = np.where(fold_of_all != -1)[0]
    rest_idx = rest_idx[fold_of_all[rest_idx] != -2]
    rest = train.iloc[rest_idx].reset_index(drop=True)
    hold = train.iloc[hold_idx]
    yr = rest[targets[0]].to_numpy()
    fold_of = np.zeros(len(rest), dtype=int)

    if scheme in ("time", "group_time"):
        tr_t = t_tr[rest_idx]
        order = np.argsort(tr_t, kind="stable")
        # k + 1 contiguous blocks: block 0 only trains; validation blocks 1..k (expanding windows).
        blocks = np.array_split(order, k + 1)
        for b, ix in enumerate(blocks):
            fold_of[ix] = b
        info["purge"] = float(CV["purge"]) if CV.get("purge") is not None else max(info["gap"], info["horizon"])
        info["embargo"] = float(CV["embargo"]) if CV.get("embargo") is not None else max(info["gap"], info["horizon"])
    elif scheme in ("group", "stratified_group"):
        gr = g_tr[rest_idx]
        kk = min(k, len(np.unique(gr)))
        if scheme == "stratified_group" and classif and can_stratify(yr):
            sp = StratifiedGroupKFold(kk, shuffle=True, random_state=seed).split(rest, yr, gr)
        else:
            sp = GroupKFold(kk).split(rest, yr, gr)
        for f, (_, va) in enumerate(sp):
            fold_of[va] = f
    elif scheme == "stratified" and classif and can_stratify(yr) and pd.Series(yr).value_counts().min() >= k:
        for f, (_, va) in enumerate(StratifiedKFold(k, shuffle=True, random_state=seed).split(rest, yr)):
            fold_of[va] = f
    else:
        for f, (_, va) in enumerate(KFold(k, shuffle=True, random_state=seed).split(rest)):
            fold_of[va] = f

    folds = {str(i): int(f) for i, f in zip(rest[idc], fold_of)}
    dropped = train.iloc[np.where(fold_of_all == -2)[0]][idc]
    for i in dropped:
        folds[str(i)] = -2
    split = {"holdout_ids": [str(i) for i in hold[idc]], "folds": folds, "seed": seed}
    split.update({kk: vv for kk, vv in info.items() if vv is not None})
    if t_tr is not None and scheme in ("time", "group_time"):
        split["keys"] = {str(i): (None if np.isnan(v) else float(v)) for i, v in zip(train[idc], t_tr)}
    with open(os.path.join(WORK, "hk_split.json"), "w") as f:
        json.dump(split, f)
    hold[[idc] + targets].to_csv(os.path.join(WORK, "hk_holdout_labels.csv"), index=False)
    # Bootstrap blocks: groups (series), or time units (days when >= 10 of them, else 50 runs).
    if scheme in ("group", "stratified_group", "group_time"):
        blk = hold[gcol].astype(str).to_numpy()
    elif scheme == "time":
        th = t_tr[hold_idx]
        day = np.floor(th / 86400.0)
        if train[tcol].dtype.kind not in "iuf" and len(np.unique(day)) >= 10:
            blk = day.astype(np.int64).astype(str)
        else:
            nb = int(min(max(len(th) // 20, 10), 200))
            ranks = np.argsort(np.argsort(th, kind="stable"), kind="stable")
            blk = (ranks * nb // max(len(th), 1)).astype(str)
    else:
        blk = None
    if blk is not None:
        pd.DataFrame({idc: hold[idc].to_numpy(), "block": blk}).to_csv(os.path.join(WORK, "hk_holdout_blocks.csv"), index=False)
    rest.sample(n=min(2000, len(rest)), random_state=seed).to_csv(
        os.path.join(WORK, "hk_sample_train.csv"), index=False)
    test.sample(n=min(1000, len(test)), random_state=seed).to_csv(
        os.path.join(WORK, "hk_sample_test.csv"), index=False)

    prof = profile(train, test, targets)
    prof["n_holdout"] = int(len(hold))
    prof["n_dropped_gap"] = int((fold_of_all == -2).sum())
    prof["split"] = {kk: vv for kk, vv in info.items() if not isinstance(vv, (list, dict))}
    # Mimic: the chosen holdout vs a random holdout of the same size, each separated from test.
    if cfg.get("mimic", True) and len(test) >= 50:
        try:
            drop = [idc] + list(targets) + [c for c in (tcol, gcol) if c]
            rnd = train.iloc[holdout_random(train, y, False, seed + 1, len(hold) / max(n, 1))]
            m_h, _ = adv_auc(hold, test, drop, seed)
            m_r, _ = adv_auc(rnd, test, drop, seed)
            prof["mimic"] = {"holdout_auc": m_h, "random_auc": m_r}
        except Exception as e:  # never fail the split for its report
            prof["mimic"] = {"error": str(e)[:200]}
    # Untapped signal (wave2-C S1): the input files, and what separates train from test.
    try:
        prof["files"] = list_files(d)
    except Exception as e:
        prof["files_error"] = str(e)[:200]
    if cfg.get("shift", True) and len(test) >= 50:
        try:
            drop = [idc] + list(targets) + [c for c in (tcol, gcol) if c]
            auc, top = adv_auc(train, test, drop, seed + 2)
            if auc is not None:
                prof["shift"] = {"auc": auc, "top": top}
        except Exception as e:  # never fail the split for its report
            prof["shift"] = {"error": str(e)[:200]}
    text = json.dumps(prof)
    if len(text) > 12000:
        prof["columns"] = prof["columns"][:20]
        prof["files"] = prof.get("files", [])[:15]
        prof["null_counts_train"] = dict(list(prof["null_counts_train"].items())[:10])
        prof["null_counts_test"] = dict(list(prof["null_counts_test"].items())[:10])
        text = json.dumps(prof)
    print("HK_PROFILE " + text, flush=True)


if not os.environ.get("HK_SPLIT_IMPORT_ONLY"):
    main()
