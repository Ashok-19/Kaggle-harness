"""hk adapter blend (wave-2 E1, docs/adaptive-validation.md "Blending"): the harness CPU kernel
that blends banked candidates of an adapter competition through the adapter's optional
`combine(preds_list, weights)`. Adapter metrics can be slow, so this never runs on the harness
machine. Harness-owned: no worker code runs here, only the pinned adapter.

The kernel script defines HK_CONFIG and ADAPTER_SRC before this file. HK_CONFIG holds the open
holdout uids (the sealed vault's are listed apart and never scored here), the holdout groups,
and each member's holdout and test predictions (gzip + base64 of the files the experiment
kernels wrote with the adapter's `save_preds`). The competition is attached (labels of the open
uids, via `labels`) and so is the adapter data kernel's output (for `to_submission`).

Greedy equal-weight forward selection: start from the best member, add the member that
improves the metric most, at most `max_members`, stop when nothing improves. Cross-fitted on two
halves of the holdout groups: members chosen on half A predict half B and vice versa, so no
unit's blended prediction comes from a choice that saw its label. The selection on all open
units then predicts the vault and test. The harness scores the out-of-fold file locally and
compares it with the best single member by the adapter's paired rule (unit bootstrap, or fixed
resamples for non-decomposable metrics).

Writes hk_holdout_preds.csv (out-of-fold open units + vault units), hk_test_preds.csv and the
submission (adapter `to_submission`), and prints one HK_RESULT line.
"""
import base64
import gzip
import json
import os
import random
import tempfile
import traceback
import types

CFG = HK_CONFIG  # noqa: F821
ROOT = os.environ.get("HK_INPUT_DIR", "/kaggle/input")
WORK = os.environ.get("HK_WORK_DIR", "/kaggle/working")
DATA_MARKER = "hk_adapter_data.json"

_HK_DEFAULTS = r'''
import json as _j
def save_preds(preds, uids, path):
    import csv
    with open(path, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["uid", "pred"])
        for u, p in zip(uids, preds):
            w.writerow([str(u), _j.dumps(p, default=str)])
def load_preds(path):
    import csv
    with open(path, newline="") as f:
        rows = list(csv.reader(f))[1:]
    return [r[0] for r in rows], [_j.loads(r[1]) for r in rows]
def aggregate(scores):
    return float(sum(scores) / max(1, len(scores)))
'''


def load_adapter():
    ad = types.ModuleType("adapter")
    exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
    base = types.ModuleType("_hk_defaults")
    exec(_HK_DEFAULTS, base.__dict__)
    for name in ("save_preds", "load_preds", "aggregate"):
        if not hasattr(ad, name):
            setattr(ad, name, getattr(base, name))
    return ad


def comp_root():
    """The competition's directory: the one named after it, else the first directory with files
    outside the data kernel's output."""
    try:
        skip = data_root()
    except FileNotFoundError:
        skip = None
    first = None
    for d, _dirs, files in sorted(os.walk(ROOT)):
        if skip and (d == skip or d.startswith(skip + os.sep)):
            continue
        if os.path.basename(d) == str(CFG.get("competition")):
            return d
        if files and d != ROOT and first is None:
            first = d
    return first or ROOT


def data_root():
    for d, _dirs, files in os.walk(ROOT):
        if DATA_MARKER in files:
            return d
    raise FileNotFoundError("the adapter data kernel's output is not attached")


def _load(ad, b64, tmp, name):
    p = os.path.join(tmp, name)
    with open(p, "wb") as f:
        f.write(gzip.decompress(base64.b64decode(b64)))
    uids, preds = ad.load_preds(p)
    return dict(zip([str(u) for u in uids], preds))


def halves(uids, groups, seed):
    """Two halves of the units by group, shuffled with the seed. Pure."""
    keys = sorted(set(str(groups.get(u, "\x01" + u)) for u in uids))
    random.Random(seed).shuffle(keys)
    a = set(keys[::2])
    ha = [u for u in uids if str(groups.get(u, "\x01" + u)) in a]
    hb = [u for u in uids if str(groups.get(u, "\x01" + u)) not in a]
    return ha, hb


def better(a, b, direction):
    return a > b if direction == "max" else a < b


def combined(ad, members, idx, uids, side):
    if len(idx) == 1:
        return [members[idx[0]][side][u] for u in uids]
    preds_list = [[members[j][side][u] for u in uids] for j in idx]
    out = list(ad.combine(preds_list, [1.0 / len(idx)] * len(idx)))
    if len(out) != len(uids):
        raise ValueError("combine returned %d predictions for %d units" % (len(out), len(uids)))
    return out


def select(ad, lab, members, uids, direction, max_members):
    """Greedy equal-weight forward selection on `uids`. Returns (member indices, score)."""
    def score(idx):
        return float(ad.score(lab, uids, combined(ad, members, idx, uids, "hold")))
    singles = [score([j]) for j in range(len(members))]
    best = 0
    for j in range(1, len(singles)):
        if better(singles[j], singles[best], direction):
            best = j
    chosen, cur = [best], singles[best]
    while len(chosen) < max_members:
        step = None
        for j in range(len(members)):
            if j in chosen:
                continue
            s = score(chosen + [j])
            if better(s, step[1] if step else cur, direction):
                step = (j, s)
        if step is None or not better(step[1], cur, direction):
            break
        chosen.append(step[0])
        cur = step[1]
    return chosen, cur


def run(ad):
    if not callable(getattr(ad, "combine", None)):
        raise ValueError("the adapter has no combine(preds_list, weights)")
    direction = str(CFG.get("direction", "max")).lower()
    max_members = int(CFG.get("max_members", 4))
    seed = int(CFG.get("seed", 0))
    tmp = tempfile.mkdtemp()
    members = []
    for i, m in enumerate(CFG["members"]):
        members.append({"exp": m["exp"], "hold": _load(ad, m["hold_b64"], tmp, "h%d.csv" % i), "test": _load(ad, m["test_b64"], tmp, "t%d.csv" % i)})
    # Units every member predicted (a member missing a unit would make the halves unequal).
    open_uids = [str(u) for u in CFG["open_uids"] if all(str(u) in m["hold"] for m in members)]
    vault_uids = [str(u) for u in CFG.get("vault_uids") or [] if all(str(u) in m["hold"] for m in members)]
    if len(open_uids) < len(CFG["open_uids"]):
        raise ValueError("%d open units lack a prediction from some member" % (len(CFG["open_uids"]) - len(open_uids)))
    tids = [u for u in members[0]["test"] if all(u in m["test"] for m in members)]
    if len(tids) != len(members[0]["test"]):
        raise ValueError("members predict different test units")
    groups = {str(k): str(v) for k, v in (CFG.get("groups") or {}).items()}
    ha, hb = halves(open_uids, groups, seed)
    if not ha or not hb:
        raise ValueError("fewer than 2 holdout groups: no cross-fitting")
    lab = ad.labels(comp_root(), open_uids)
    sel_a, score_a = select(ad, lab, members, ha, direction, max_members)
    sel_b, score_b = select(ad, lab, members, hb, direction, max_members)
    # Cross-fitted: half B is predicted by the members chosen on half A, and vice versa.
    oof = dict(zip(hb, combined(ad, members, sel_a, hb, "hold")))
    oof.update(zip(ha, combined(ad, members, sel_b, ha, "hold")))
    final, score_all = select(ad, lab, members, open_uids, direction, max_members)
    uids = list(open_uids)
    preds = [oof[u] for u in open_uids]
    if vault_uids:
        uids += vault_uids
        preds += combined(ad, members, final, vault_uids, "hold")
    ad.save_preds(preds, uids, os.path.join(WORK, "hk_holdout_preds.csv"))
    test = combined(ad, members, final, tids, "test")
    ad.save_preds(test, tids, os.path.join(WORK, "hk_test_preds.csv"))
    ad.to_submission(test, tids, data_root(), WORK)
    name = lambda idx: [members[j]["exp"] for j in idx]  # noqa: E731
    return {"ok": True, "mode": "adapter_blend", "exp": CFG.get("exp"), "half_a": name(sel_a), "half_b": name(sel_b),
            "final": name(final), "score_a_in_sample": score_a, "score_b_in_sample": score_b,
            "score_final_in_sample": score_all, "n_open": len(open_uids), "n_vault": len(vault_uids), "n_test": len(tids)}


def main():
    try:
        r = run(load_adapter())
    except Exception as e:  # noqa: BLE001
        r = {"ok": False, "mode": "adapter_blend", "exp": CFG.get("exp"), "error": "%s: %s" % (type(e).__name__, traceback.format_exc()[-2500:])}
    print("HK_RESULT " + json.dumps(r, default=str))


main()
