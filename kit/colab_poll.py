# Sent with `colab exec` each tick: one sentinel line with the job's state (docs/colab.md).
import json as _j, os as _o, time as _t
_W = "/kaggle/working"
_s = {"launched": _o.path.exists("/content/hk/launched"), "done": None, "files": {}}
try:
    _s["done"] = _j.load(open(_o.path.join(_W, "hk.done")))
except Exception:
    pass
for _n in ("hk.log", "hk_env.json", "hk_holdout_preds.csv", "submission.csv", "hk_model/manifest.json",
           "hk_holdout_proba.csv", "hk_test_proba.csv", "hk_test_preds.csv"):
    _p = _o.path.join(_W, _n)
    if _o.path.exists(_p):
        _s["files"][_n] = _o.path.getsize(_p)
try:
    _s["boot_log"] = open("/content/hk/boot.log").read()[-1500:]
except Exception:
    pass
_s["now"] = _t.time()
print("HKCOLAB " + _j.dumps(_s))
