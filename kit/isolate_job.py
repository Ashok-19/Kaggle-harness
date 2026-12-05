"""hk data job: label-free inputs for experiment kernels. Harness-owned kernel, CPU only.

Experiment kernels run agent code in the same process as the score cell. If they attached the
competition, the full train file (holdout labels included) would be on disk for agent code to
read. They attach this kernel's output instead:

- hk_data_fit.parquet: the fit side (train minus the holdout and the split's gap rows), labelled;
- hk_data_holdout_x.parquet: the holdout's features, targets dropped;
- hk_data_test.parquet: the test features;
- hk_data_meta.json: row counts, the class list (classification), the split hash;
- the sample submission (no labels), for full runs.

Refit mode (CFG["mode"] == "refit", docs/mechanics.md §6: the endgame refit's data):

- hk_data_refit.parquet: the fit side plus the open holdout rows the harness lists in `add_b64`
  (canary rows included; under a time scheme only rows before the vault, minus the purge),
  labelled;
- hk_data_vault_x.parquet: the sealed vault rows' features, targets dropped;
- hk_data_test.parquet, hk_data_meta.json (mode "refit"), the sample submission.

Vault labels never leave this kernel either: the harness scores refit predictions on the vault.

Holdout labels never leave the split job's output, which is downloaded by the harness and never
attached to a kernel. The harness scores holdout predictions locally (rescore.rs).
"""
import base64
import gzip
import hashlib
import json
import os
import shutil

import pandas as pd

CFG = HK_CONFIG  # noqa: F821 (set by the kernel script)
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")


def find_dir(root, train_file, test_file):
    best = None
    for d, _dirs, files in os.walk(root):
        if train_file in files:
            if test_file in files:
                return d
            best = best or d
    if best is None:
        raise FileNotFoundError("%s not found under %s" % (train_file, root))
    return best


def read(p):
    return pd.read_parquet(p) if p.endswith(".parquet") else pd.read_csv(p)


def unpack_ids(b64):
    return set(str(i) for i in json.loads(gzip.decompress(base64.b64decode(b64))))


def main():
    split = json.loads(gzip.decompress(base64.b64decode(CFG["split_b64"])))
    refit = CFG.get("mode") == "refit"
    idc, targets = CFG["id_col"], CFG["target_cols"]
    d = find_dir(ROOT, CFG["train_file"], CFG["test_file"])
    train = read(os.path.join(d, CFG["train_file"]))
    test = read(os.path.join(d, CFG["test_file"]))
    ids = train[idc].astype(str)
    hold = set(str(i) for i in split["holdout_ids"])
    dropped = set(k for k, v in split.get("folds", {}).items() if int(v) == -2)
    hmask = ids.isin(hold).to_numpy()
    dmask = ids.isin(dropped).to_numpy() & ~hmask
    if int(hmask.sum()) != len(hold):
        raise ValueError("split holds %d holdout ids, train has %d of them" % (len(hold), int(hmask.sum())))
    tx = test.drop(columns=[c for c in targets if c in test.columns]).reset_index(drop=True)
    # The holdout stands in for test: exactly test's feature columns (train-only ones stay in fit).
    hcols = [c for c in tx.columns if c in train.columns]
    if idc not in hcols:
        hcols = [idc] + hcols
    os.makedirs(WORK, exist_ok=True)
    extra = {}
    if refit:
        vault, add = unpack_ids(CFG["vault_b64"]), unpack_ids(CFG["add_b64"])
        if not vault or not vault <= hold:
            raise ValueError("refit: the vault ids must be holdout ids")
        if add & vault or not add <= hold:
            raise ValueError("refit: added rows must be open holdout rows, never vault rows")
        vmask = ids.isin(vault).to_numpy()
        amask = ids.isin(add).to_numpy()
        if int(vmask.sum()) != len(vault) or int(amask.sum()) != len(add):
            raise ValueError("refit: train holds %d of %d vault ids and %d of %d added ids" % (int(vmask.sum()), len(vault), int(amask.sum()), len(add)))
        fit = train[(~hmask & ~dmask) | amask].reset_index(drop=True)
        vx = train[vmask][hcols].reset_index(drop=True)
        fit.to_parquet(os.path.join(WORK, "hk_data_refit.parquet"), index=False)
        vx.to_parquet(os.path.join(WORK, "hk_data_vault_x.parquet"), index=False)
        extra = {"mode": "refit", "n_added": int(amask.sum()), "n_vault": int(len(vx))}
    else:
        fit = train[~hmask & ~dmask].reset_index(drop=True)
        hx = train[hmask][hcols].reset_index(drop=True)
        fit.to_parquet(os.path.join(WORK, "hk_data_fit.parquet"), index=False)
        hx.to_parquet(os.path.join(WORK, "hk_data_holdout_x.parquet"), index=False)
    tx.to_parquet(os.path.join(WORK, "hk_data_test.parquet"), index=False)
    classes = None
    if CFG["task"] != "regression":
        classes = sorted(pd.unique(train[targets[0]]).tolist())
        classes = [c.item() if hasattr(c, "item") else c for c in classes]
    meta = {
        "n_fit": int(len(fit)), "n_holdout": int(hmask.sum()), "n_test": int(len(tx)), "n_dropped": int(dmask.sum()),
        "classes": classes, "split_sha": hashlib.sha256(CFG["split_b64"].encode()).hexdigest(),
    }
    meta.update(extra)
    # The sample submission holds no labels; full runs conform the submission to it.
    ss = CFG.get("sample_submission")
    if ss:
        src = os.path.join(d, ss)
        if not os.path.exists(src):
            src = os.path.join(find_dir(ROOT, ss, ss), ss)
        shutil.copyfile(src, os.path.join(WORK, os.path.basename(ss)))
    with open(os.path.join(WORK, "hk_data_meta.json"), "w") as f:
        json.dump(meta, f)
    print("HK_RESULT " + json.dumps(dict(meta, ok=True, mode="refit_data" if refit else "data")))


try:
    main()
except Exception as e:  # noqa: BLE001
    import traceback
    print("HK_RESULT " + json.dumps({"ok": False, "mode": "refit_data" if CFG.get("mode") == "refit" else "data", "error": "%s: %s" % (type(e).__name__, traceback.format_exc()[-1500:])}))
    raise
