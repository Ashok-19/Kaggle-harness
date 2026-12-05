"""hk adapter metric step: the harness scores holdout predictions with the pinned adapter's
metric, on this machine under the local limits, never next to worker code. Reads
argv[1]=labels, argv[2]=predictions, optional argv[3]=options JSON; prints one JSON line
{score, units: {uid: score} | null, n} (plus the resample fields below when asked).
The script defines ADAPTER_SRC before this file.

The sealed vault (crates/harnessd/src/vault.rs): when `vault_uids.json` sits next to the labels,
its uids are left out of every score, unless the options ask for {"scope": "vault"}, which
scores only them.

Non-decomposable metrics (docs/adaptive-validation.md): options {"resamples": {"b", "seed",
"groups"}} also score B fixed half-samples of the groups (without replacement, so no unit
repeats; a half-sample's spread matches the bootstrap's). The draws depend only on the seed and
the sorted unit set, so two runs with the same options are scored on the same sets: "resamples"
(a failed one is null), "resample_units" (groups) and "resample_key" (hash of the unit set)."""
import hashlib
import json
import os
import random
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


def _scope(uids, preds, vault, scope):
    """The units in scope: the open ones (not in the vault) or the vault's."""
    want = scope == "vault"
    keep = [i for i, u in enumerate(uids) if (u in vault) == want]
    return [uids[i] for i in keep], [preds[i] for i in keep]


def _resamples(ad, lab, uids, preds, rs):
    """Scores on B fixed half-samples of the groups; None where the metric fails."""
    groups = rs.get("groups") or {}
    order = sorted(range(len(uids)), key=lambda i: uids[i])
    members = {}
    for i in order:
        members.setdefault(str(groups.get(uids[i], "\x01" + uids[i])), []).append(i)
    keys = sorted(members)
    rng = random.Random(int(rs.get("seed", 0)))
    half = max(1, len(keys) // 2)
    out = []
    for _ in range(int(rs.get("b", 200))):
        idx = [i for g in sorted(rng.sample(keys, half)) for i in members[g]]
        try:
            v = float(ad.score(lab, [uids[i] for i in idx], [preds[i] for i in idx]))
            out.append(v if v == v and abs(v) != float("inf") else None)
        except Exception:
            out.append(None)
    key = hashlib.sha256("\n".join(sorted(uids)).encode()).hexdigest()
    return out, len(keys), key


def main(argv):
    ad = types.ModuleType("adapter")
    exec(compile(ADAPTER_SRC, "adapter.py", "exec"), ad.__dict__)  # noqa: F821
    ad = _with_defaults(ad)
    opts = {}
    if len(argv) > 3:
        with open(argv[3]) as f:
            opts = json.load(f)
    vpath = os.path.join(os.path.dirname(os.path.abspath(argv[1])), "vault_uids.json")
    vault = set()
    if os.path.exists(vpath):
        with open(vpath) as f:
            vault = set(str(u) for u in json.load(f).get("uids", []))
    lab = ad.load_labels(argv[1])
    uids, preds = ad.load_preds(argv[2])
    uids = [str(u) for u in uids]
    scope = opts.get("scope", "open")
    uids, preds = _scope(uids, preds, vault, scope)
    if not uids:
        raise SystemExit("no %s units to score" % scope)
    units = None
    if getattr(ad, "DECOMPOSABLE", True):
        us = [float(x) for x in ad.unit_scores(lab, uids, preds)]
        if len(us) != len(uids):
            raise SystemExit("unit_scores returned %d scores for %d units" % (len(us), len(uids)))
        units = dict(zip(uids, us))
    s = float(ad.score(lab, uids, preds))
    res = {"score": s, "units": units, "n": len(uids), "scope": scope}
    if opts.get("resamples") and units is None:
        res["resamples"], res["resample_units"], res["resample_key"] = _resamples(ad, lab, uids, preds, opts["resamples"])
    print(json.dumps(res))


main(sys.argv)
