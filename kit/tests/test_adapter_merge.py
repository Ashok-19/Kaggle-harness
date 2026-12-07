# Fixtures for kit/adapter_jobs.py merged_predict (one predict over holdout + test).
# Run: python3 kit/tests/test_adapter_merge.py kit/adapter_jobs.py (adapter.rs runs it).
import sys, types, random
import pandas as pd
src = open(sys.argv[1]).read()
src = src[:src.index("\ndef main(")]
ns = {"HK_CONFIG": {}, "__name__": "kit"}
exec(src, ns)
mp = ns["merged_predict"]

def frame(ids, rows=3):
    r = [{"uid": u, "v": i} for u in ids for i in range(rows)]
    df = pd.DataFrame(r); df["uid"] = df["uid"].astype(str)
    return df.sort_values("uid", kind="stable").reset_index(drop=True)

class Ad: pass
ad = Ad()
def mk(fn):
    m = types.SimpleNamespace(); m.predict = fn; return m
sorted_sol = mk(lambda model, x: [("p", u) for u in sorted(x["uid"].unique())])
firstseen = mk(lambda model, x: [("p", u) for u in x["uid"].unique()])  # same as sorted after the kit sorts
batchdep = mk(lambda model, x: [("p", u, len(x)) for u in sorted(x["uid"].unique())])
cheap = mk(lambda model, x: [("p", u) for u in sorted(x["uid"].unique())])

rng = random.Random(0)
ids = ["m_%06x" % rng.getrandbits(24) for _ in range(400)]
H, T = sorted(ids[:300]), sorted(ids[300:])
def run(sol, h=H, t=T, hx=None, tx=None):
    res = {}
    out = mp(sol, None, ad, frame(h) if hx is None else hx, h, frame(t) if tx is None else tx, t, 0, res)
    return out, res

out, res = run(sorted_sol)
assert out and res["merged"], res
assert out[0] == [("p", u) for u in H] and out[1] == [("p", u) for u in T], "split by position"
print("sorted ok", res["merge_note"], res.get("merge_probe_agree"))
out, res = run(firstseen); assert out, res; print("first-seen ok")
out, res = run(batchdep); assert out is None and "probe" in res["merge_note"], res; print("batch-dependent refused:", res["merge_note"])
hh = ["H%04d" % i for i in range(300)]; tt = ["T%04d" % i for i in range(100)]
out, res = run(sorted_sol, hh, tt); assert out is None and "blocks" in res["merge_note"], res; print("blocks refused")
out, res = run(sorted_sol, H, H[:50]); assert out is None and "share" in res["merge_note"]; print("shared ids refused")
# int test ids
ti = list(range(10**6, 10**6 + 100)); hi = list(range(100, 400))
out, res = run(mk(lambda model, x: [("p", u) for u in sorted(x["uid"].unique())]), [str(x) for x in hi], ti)
print("int ids:", res["merge_note"], out is not None)
# one row per unit, no sorted order -> refused (no guessing)
hx = pd.DataFrame({"a": range(300)}); tx = pd.DataFrame({"a": range(300, 400)})
res = {}; o = mp(sorted_sol, None, ad, hx, [str(i) for i in range(300)], tx, [str(i) for i in range(300,400)], 0, res)
print("no unit column:", res["merge_note"], o is not None)
# hook path
ad2 = Ad()
def mi(a, au, b, bu):
    order = [(u, "a") for u in au] + [(u, "b") for u in bu]
    random.Random(1).shuffle(order)
    return [u for u, _ in order], order
ad2.merge_inputs = mi; ad2.subset_holdout = lambda x, uids: list(uids)
hsol = mk(lambda model, x: [("p", u) for u in x])
res = {}; o = mp(hsol, None, ad2, list(H), H, list(T), T, 0, res)
assert o and o[0] == [("p", u) for u in H] and o[1] == [("p", u) for u in T], res
print("hook ok", res["merge_note"], res.get("merge_probe_agree"))
print("ALL OK")
