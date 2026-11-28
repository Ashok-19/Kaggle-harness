"""hk split job: builds the holdout and folds. Harness-owned kernel, CPU only.

The kernel script defines HK_CONFIG before this source. Outputs go to HK_WORK_DIR.
"""
import json
import os

import numpy as np
import pandas as pd
from sklearn.model_selection import KFold, StratifiedKFold, train_test_split

cfg = globals().get("HK_CONFIG")
if cfg is None:
    with open(os.environ["HK_CONFIG_FILE"]) as _f:
        cfg = json.load(_f)

ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")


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


def can_stratify(y):
    vc = pd.Series(y).value_counts()
    return len(vc) > 1 and vc.min() >= 2


def profile(train, test, targets):
    idc = cfg["id_col"]
    kinds = {}
    for c in train.columns:
        k = str(train[c].dtype)
        kinds[k] = kinds.get(k, 0) + 1
    nulls = train.isna().sum()
    nulls = nulls[nulls > 0].sort_values(ascending=False).head(30)
    cols = [{"name": str(c), "dtype": str(train[c].dtype), "nunique": int(train[c].nunique())}
            for c in list(train.columns)[:80]]
    tdist = {}
    for t in targets[:5]:
        if cfg["task"] == "regression":
            tdist[t] = {k: float(v) for k, v in train[t].describe().items()}
        else:
            tdist[t] = {str(k): int(v) for k, v in train[t].value_counts().head(20).items()}
    return {"n_train": int(len(train)), "n_test": int(len(test)), "n_cols": int(train.shape[1]),
            "id_col": idc, "dtype_counts": kinds, "columns": cols, "target_distribution": tdist,
            "null_counts_train": {str(k): int(v) for k, v in nulls.items()},
            "null_counts_test": {str(k): int(v) for k, v in
                                 test.isna().sum()[lambda s: s > 0].sort_values(ascending=False).head(30).items()},
            "test_cols_missing_vs_train": [c for c in train.columns if c not in test.columns and c not in targets]}


def main():
    os.makedirs(WORK, exist_ok=True)
    d = find_dir()
    train = pd.read_csv(os.path.join(d, cfg["train_file"]))
    test = pd.read_csv(os.path.join(d, cfg["test_file"]))
    idc, targets, seed = cfg["id_col"], cfg["target_cols"], int(cfg["seed"])
    classif = cfg["task"] in ("binary", "multiclass")
    y = train[targets[0]].to_numpy()

    idx = np.arange(len(train))
    strat = y if classif and can_stratify(y) else None
    rest_idx, hold_idx = train_test_split(idx, test_size=float(cfg["holdout_frac"]),
                                          random_state=seed, shuffle=True, stratify=strat)
    rest_idx = np.sort(rest_idx)
    hold_idx = np.sort(hold_idx)
    rest = train.iloc[rest_idx].reset_index(drop=True)
    hold = train.iloc[hold_idx]

    k = int(cfg["n_folds"])
    yr = rest[targets[0]].to_numpy()
    if classif and can_stratify(yr) and pd.Series(yr).value_counts().min() >= k:
        fold_of = np.zeros(len(rest), dtype=int)
        for f, (_, va) in enumerate(StratifiedKFold(k, shuffle=True, random_state=seed).split(rest, yr)):
            fold_of[va] = f
    else:
        fold_of = np.zeros(len(rest), dtype=int)
        for f, (_, va) in enumerate(KFold(k, shuffle=True, random_state=seed).split(rest)):
            fold_of[va] = f

    split = {"holdout_ids": [str(i) for i in hold[idc]],
             "folds": {str(i): int(f) for i, f in zip(rest[idc], fold_of)},
             "seed": seed}
    with open(os.path.join(WORK, "hk_split.json"), "w") as f:
        json.dump(split, f)
    hold[[idc] + targets].to_csv(os.path.join(WORK, "hk_holdout_labels.csv"), index=False)
    rest.sample(n=min(2000, len(rest)), random_state=seed).to_csv(
        os.path.join(WORK, "hk_sample_train.csv"), index=False)
    test.sample(n=min(1000, len(test)), random_state=seed).to_csv(
        os.path.join(WORK, "hk_sample_test.csv"), index=False)

    prof = profile(train, test, targets)
    prof["n_holdout"] = int(len(hold))
    text = json.dumps(prof)
    if len(text) > 12000:
        prof["columns"] = prof["columns"][:20]
        prof["null_counts_train"] = dict(list(prof["null_counts_train"].items())[:10])
        prof["null_counts_test"] = dict(list(prof["null_counts_test"].items())[:10])
        text = json.dumps(prof)
    print("HK_PROFILE " + text, flush=True)


main()
