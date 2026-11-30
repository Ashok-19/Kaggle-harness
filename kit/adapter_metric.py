"""hk adapter metric step: the harness scores holdout predictions with the pinned adapter's
metric, on this machine under the local limits, never next to worker code. Reads
argv[1]=labels, argv[2]=predictions; prints one JSON line {score, units: {uid: score} | null, n}.
The script defines ADAPTER_SRC before this file."""
import json
import sys
import types

_HK_DEFAULTS = r'''
import json as _j
def save_labels(lab, path):
    with open(path, "w") as f:
        _j.dump(lab, f)
def load_labels(path):
    with open(path) as f:
        return _j.load(f)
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


def _with_defaults(ad):
    import types as _t
    base = _t.ModuleType("_hk_defaults")
    exec(_HK_DEFAULTS, base.__dict__)
    for name in ("save_labels", "load_labels", "save_preds", "load_preds", "aggregate"):
        if not hasattr(ad, name):
            setattr(ad, name, getattr(base, name))
    return ad


ad = types.ModuleType("adapter")
exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
ad = _with_defaults(ad)
lab = ad.load_labels(sys.argv[1])
uids, preds = ad.load_preds(sys.argv[2])
uids = [str(u) for u in uids]
units = None
if getattr(ad, "DECOMPOSABLE", True):
    us = [float(x) for x in ad.unit_scores(lab, uids, preds)]
    if len(us) != len(uids):
        raise SystemExit("unit_scores returned %d scores for %d units" % (len(us), len(uids)))
    units = dict(zip(uids, us))
s = float(ad.score(lab, uids, preds))
print(json.dumps({"score": s, "units": units, "n": len(uids)}))
