"""hk local check for adapter competitions: run a solution on the small local sample.

usage: $HK_PY _sample/run_local.py <exp>/solution.py

The sample (`_sample/data`) was written by the pinned adapter's `prepare()` from a few hundred
fit units; its "holdout" is more fit units, so it holds no real holdout input. This runs exactly
what the experiment kernel runs: `fit(load_fit(data), holdout_inputs)`, `predict` on the
holdout and on test, and the adapter's `check_preds`. It does not score (labels stay on Kaggle).
"""
import json
import os
import sys
import time
import traceback
import types

HERE = os.path.dirname(os.path.abspath(__file__))


def load(path, name):
    m = types.ModuleType(name)
    with open(path) as f:
        src = f.read()
    m.__file__ = path
    exec(compile(src, path, "exec"), m.__dict__)
    return m


def main():
    if len(sys.argv) < 2:
        print("usage: run_local.py <exp>/solution.py")
        return 2
    data = os.path.join(HERE, "data")
    if not os.path.isdir(data):
        print("no local sample yet (it comes with the data kernel); check syntax with `python3 -m py_compile` and submit: the smoke kernel runs it on Kaggle")
        return 2
    ad = load(os.path.join(HERE, "adapter.py"), "adapter")
    sol = load(sys.argv[1], "solution")
    out = {"ok": False}
    try:
        t0 = time.time()
        train = ad.load_fit(data)
        huids, hx = ad.load_holdout(data)
        model = sol.fit(train, hx)
        out["fit_s"] = round(time.time() - t0, 2)
        p = list(sol.predict(model, hx))
        if hasattr(ad, "check_preds"):
            ad.check_preds(p, list(map(str, huids)))
        out["n_holdout"] = len(huids)
        out["example_pred"] = str(p[0])[:300] if p else None
        try:
            tids, tx = ad.load_test(data)
            pt = list(sol.predict(model, tx))
            if hasattr(ad, "check_preds"):
                ad.check_preds(pt, list(map(str, tids)))
            out["n_test"] = len(tids)
        except FileNotFoundError:
            out["n_test"] = None
        out["ok"] = True
    except Exception as e:  # noqa: BLE001
        out["error"] = "%s: %s" % (type(e).__name__, traceback.format_exc()[-2500:])
    print("HK_LOCAL " + json.dumps(out, default=str))
    return 0 if out["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
