"""hk adapter metric step: the harness scores holdout predictions with the pinned adapter's
metric, on this machine under the local limits, never next to worker code. Reads
argv[1]=labels, argv[2]=predictions; prints one JSON line {score, units: {uid: score} | null, n}.
The script defines ADAPTER_SRC before this file."""
import json
import sys
import types

ad = types.ModuleType("adapter")
exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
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
