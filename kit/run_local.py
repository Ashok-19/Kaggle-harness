"""Local check of a solution on the labelled sample. Never sees holdout labels.

Usage, from work/:  python3 _sample/run_local.py <exp>/solution.py
Expects hk.py (the kit), hk_config.json, train.csv and test.csv next to this file.

GPU code: `HK_DEVICE=cuda python3 _sample/run_local.py <exp>/solution.py` checks that the device
code paths run on the local GPU (capped VRAM, inside the jail) on at most 256 rows. It never
trains a real model: training happens in Kaggle kernels.
"""
import importlib.util
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
# work/ (parent of _sample/) holds hklib/, the frozen component library.
sys.path.insert(0, os.path.dirname(HERE))

import numpy as np  # noqa: E402
import pandas as pd  # noqa: E402

import hk  # noqa: E402


def fail(msg):
    print("LOCAL_CHECK FAILED: " + msg)
    sys.exit(1)


def check(pred, n, name):
    if isinstance(pred, (pd.DataFrame, pd.Series)):
        pred = pred.to_numpy()
    pred = np.asarray(pred)
    T = len(hk.TARGET_COLS)
    multi = hk.TASK == "multiclass" and hk.METRIC == "logloss"
    if pred.ndim == 2 and pred.shape[1] == 1:
        pred = pred[:, 0]
    if pred.shape[0] != n or (T > 1 and pred.ndim != 2) or (T == 1 and not multi and pred.ndim != 1):
        fail("%s predictions have shape %s for %d rows (targets=%d)" % (name, pred.shape, n, T))
    if pred.dtype.kind in "biuf":
        if pred.dtype.kind == "f" and not np.isfinite(pred).all():
            fail("%s predictions contain NaN/inf" % name)
    elif hk.METRIC not in ("accuracy", "f1"):
        fail("%s predictions are not numeric (%s)" % (name, pred.dtype))
    elif pd.isna(pred).any():
        fail("%s predictions contain missing values" % name)
    return pred


def main():
    if len(sys.argv) != 2:
        fail("usage: python3 _sample/run_local.py <exp>/solution.py")
    path = os.path.abspath(sys.argv[1])
    spec = importlib.util.spec_from_file_location("solution", path)
    sol = importlib.util.module_from_spec(spec)
    sys.modules["solution"] = sol
    spec.loader.exec_module(sol)
    for fn in ("fit", "predict"):
        if not callable(getattr(sol, fn, None)):
            fail("solution has no %s()" % fn)

    train = pd.read_csv(os.path.join(HERE, "train.csv"))
    test = pd.read_csv(os.path.join(HERE, "test.csv"))
    gpu_check = os.environ.get("HK_DEVICE") == "cuda"
    if gpu_check:
        if hk.DEVICE != "cuda":
            fail("HK_DEVICE=cuda but no usable GPU here (hk.DEVICE=%s); the kernel will still use one" % hk.DEVICE)
        train = train.sample(n=min(256, len(train)), random_state=hk.SEED).reset_index(drop=True)
        test = test.head(64)
    f = hk.folds(train)
    val_mask = f == 0
    if val_mask.sum() < 10 or val_mask.all():
        val_mask = np.random.RandomState(hk.SEED).rand(len(train)) < 0.2
    tr, va = train[~val_mask].reset_index(drop=True), train[val_mask].reset_index(drop=True)
    # The same feature view as the score cell: excluded columns dropped, validation = test's columns.
    excl = [c for c in hk.EXCLUDE if c != hk.ID_COL and c not in hk.TARGET_COLS]
    tr = tr.drop(columns=[c for c in excl if c in tr.columns])
    x_te = test.drop(columns=[c for c in hk.TARGET_COLS + excl if c in test.columns])
    vcols = [c for c in x_te.columns if c in va.columns]
    if hk.ID_COL in va.columns and hk.ID_COL not in vcols:
        vcols = [hk.ID_COL] + vcols
    x_va = va[vcols]
    unlabeled = pd.concat([x_va, x_te], ignore_index=True)

    t0 = time.time()
    model = sol.fit(tr.copy(), unlabeled.copy())
    p_va = check(sol.predict(model, x_va.copy()), len(x_va), "validation")
    p_te = check(sol.predict(model, x_te.copy()), len(x_te), "test")
    y = va[hk.TARGET_COLS[0]].to_numpy() if len(hk.TARGET_COLS) == 1 else va[hk.TARGET_COLS].to_numpy()
    classes = np.unique(train[hk.TARGET_COLS[0]].to_numpy()) if hk.TASK == "multiclass" else None
    s = hk.score(y, p_va, classes=classes) if hk.METRIC == "logloss" else hk.score(y, p_va)
    if gpu_check:
        print("LOCAL_GPU_CHECK ok: device %s (%d GPU), %d rows; device code paths ran" % (hk.DEVICE, hk.N_GPU, len(train)))
    print("LOCAL_CHECK ok: %s=%.5f (%s is better) on %d validation rows (sample fold 0); "
          "test predictions shape %s; %.1fs" % (hk.METRIC, s, hk.DIRECTION, len(va), p_te.shape, time.time() - t0))
    print("Note: this is a small-sample check, not the holdout score.")


main()
