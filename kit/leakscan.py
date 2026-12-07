# Leak scan (harness kernel, CPU, no internet). Competition-agnostic: does a public input hold the
# holdout's data more often than the test's? The test set is the control: a public source shared
# with the competition (a public library, an open dataset) holds test rows as often as holdout
# rows; an input built from the competition's train set holds holdout rows and not test rows.
# Config is prepended as HK_LEAK = {...} by the harness:
#   mounts:       {ref: [candidate mount paths]}
#   comp_mounts:  candidate mount paths of the competition's data
#   train_file, test_file, id_col, target_cols
#   holdout_ids:  [uid, ...]
#   keys:         {token: [uid, ...]}  extra answer keys (unit labels unique to one unit)
#   max_file_bytes
# Writes /kaggle/working/hk_leakscan.json:
#   {"_comp": {n_holdout_rows, n_test_rows, n_test_ids, feature_cols, error},
#    ref: {files, bytes, read_bytes, opaque_bytes, hits, id_hits, test_id_hits, row_hits,
#          row_test_hits, row_files, errors, missing}}
import gzip, hashlib, io, json, os, re, zipfile

CFG = HK_LEAK  # noqa: F821 (prepended by the harness)
TOK = re.compile(rb"[A-Za-z0-9_]{8,}")
MAX = int(CFG.get("max_file_bytes", 4 << 30))
OPAQUE = (".pt", ".pth", ".bin", ".safetensors", ".onnx", ".h5", ".hdf5", ".ckpt", ".tflite", ".pb",
          ".cbm", ".model", ".npy", ".pkl", ".pickle", ".joblib", ".msgpack", ".keras", ".xgb", ".ubj")
TABLE = (".csv", ".tsv", ".parquet", ".feather", ".csv.gz", ".tsv.gz")
CHUNK = 64 << 20
ID = CFG.get("id_col") or ""
TARGETS = set(CFG.get("target_cols") or [])
HOLD = set(str(x) for x in CFG.get("holdout_ids", []))

# ---------------------------------------------------------------- the competition's rows
comp_info = {"n_holdout_rows": 0, "n_test_rows": 0, "n_test_ids": 0, "feature_cols": [], "error": None}
train = test = None


def find(cands, name):
    for c in cands:
        p = os.path.join(c, name)
        if os.path.exists(p):
            return p
        for d, _, fs in os.walk(c):
            if name in fs:
                return os.path.join(d, name)
    return None


def read_table(path, cols=None, nrows=None):
    import pandas as pd
    low = path.lower()
    if low.endswith(".parquet"):
        return pd.read_parquet(path, columns=cols)
    if low.endswith(".feather"):
        return pd.read_feather(path, columns=cols)
    sep = "\t" if ".tsv" in low else ","
    return pd.read_csv(path, usecols=cols, nrows=nrows, sep=sep, low_memory=False)


def header(path):
    low = path.lower()
    if low.endswith(".parquet"):
        import pyarrow.parquet as pq
        return list(pq.ParquetFile(path).schema.names)
    if low.endswith(".feather"):
        import pyarrow.feather as pf
        return list(pf.read_table(path).column_names)
    return list(read_table(path, nrows=0).columns)


def norm(df):
    """Comparable strings per cell: numbers rounded to 6 decimals, text stripped. Vectorised."""
    import pandas as pd
    out = {}
    for c in df.columns:
        s = df[c]
        num = pd.to_numeric(s, errors="coerce")
        if num.notna().mean() > 0.95:
            out[c] = num.round(6).astype("float64").astype(str)
        else:
            out[c] = s.astype(str).str.strip()
    return pd.DataFrame(out)


def prints(df, cols):
    """One 64-bit fingerprint per row over `cols` (vectorised; the same function on both sides)."""
    import pandas as pd
    return pd.util.hash_pandas_object(norm(df[cols]), index=False).to_numpy()


_COMP_PRINTS = {}


def comp_prints(shared):
    """The holdout's {fingerprint: id} and the test's fingerprints on these columns, once per set."""
    k = tuple(shared)
    if k not in _COMP_PRINTS:
        _COMP_PRINTS[k] = (dict(zip(prints(train, shared), train[ID].astype(str))), set(prints(test, shared)))
    return _COMP_PRINTS[k]


try:
    tp = find(CFG["comp_mounts"], CFG["train_file"])
    sp = find(CFG["comp_mounts"], CFG["test_file"])
    if tp and sp:
        train = read_table(tp)
        test = read_table(sp)
        if ID in train.columns:
            train = train[train[ID].astype(str).isin(HOLD)]
        else:
            train = train.iloc[0:0]
        feats = [c for c in train.columns if c != ID and c not in TARGETS and c in test.columns]
        comp_info.update(n_holdout_rows=int(len(train)), n_test_rows=int(len(test)), feature_cols=feats)
    else:
        comp_info["error"] = "competition files not found"
except Exception as e:  # scan still runs on keys
    comp_info["error"] = str(e)[:200]
    train = test = None

# Ids as tokens: holdout ids, and the test's ids as the control.
KEYS = {k.encode(): v for k, v in CFG.get("keys", {}).items()}
for u in HOLD:
    if TOK.fullmatch(u.encode()):
        KEYS.setdefault(u.encode(), []).append(u)
TEST_IDS = set()
if test is not None and ID in test.columns:
    TEST_IDS = {str(x).encode() for x in test[ID].unique() if TOK.fullmatch(str(x).encode())}
comp_info["n_test_ids"] = len(TEST_IDS)

# ---------------------------------------------------------------- scanning


def scan_stream(f, found, test_found):
    tail = b""
    while True:
        b = f.read(CHUNK)
        if not b:
            break
        buf = tail + b
        m = re.search(rb"[A-Za-z0-9_]*$", buf)
        cut = m.start() if m and m.start() > 0 else len(buf)
        for t in TOK.findall(buf[:cut]):
            u = KEYS.get(t)
            if u:
                found.update((x, t == x.encode()) for x in u)
            elif t in TEST_IDS:
                test_found.add(t)
        tail = buf[cut:]
    for t in TOK.findall(tail):
        u = KEYS.get(t)
        if u:
            found.update((x, t == x.encode()) for x in u)
        elif t in TEST_IDS:
            test_found.add(t)


def scan_bytes(path, found, test_found):
    low = path.lower()
    if low.endswith(".parquet"):
        import pyarrow.parquet as pq
        pf = pq.ParquetFile(path)
        for i in range(pf.num_row_groups):
            tb = pf.read_row_group(i)
            for col in tb.columns:
                if str(col.type) in ("string", "large_string"):
                    data = "\n".join(x for x in col.to_pylist() if x).encode("utf-8", "ignore")
                    scan_stream(io.BytesIO(data), found, test_found)
    elif low.endswith(".gz"):
        with gzip.open(path, "rb") as f:
            scan_stream(f, found, test_found)
    elif low.endswith(".zip") or low.endswith(".npz"):
        with zipfile.ZipFile(path) as z:
            for n in z.namelist():
                with z.open(n) as f:
                    scan_stream(f, found, test_found)
    else:
        with open(path, "rb") as f:
            scan_stream(f, found, test_found)


def scan_rows(path, row_hits, row_test):
    """A table sharing at least half the competition's feature columns: fingerprint its rows on
    the shared columns and match them against the holdout's rows and the test's rows."""
    if train is None or test is None or not comp_info["feature_cols"]:
        return False
    feats = comp_info["feature_cols"]
    cols = header(path)
    by_low = {c.lower(): c for c in cols}
    shared = [f for f in feats if f.lower() in by_low]
    if len(shared) < max(1, len(feats) // 2):
        return False
    df = read_table(path, cols=[by_low[f.lower()] for f in shared])
    df.columns = shared
    hold, tset = comp_prints(shared)
    for h in set(prints(df, shared)):
        if h in hold:
            row_hits.add(hold[h])
        if h in tset:
            row_test.add(h)
    return True


out = {"_comp": comp_info}
for ref, cands in CFG["mounts"].items():
    root = next((p for p in cands if os.path.isdir(p)), None)
    r = {"files": 0, "bytes": 0, "read_bytes": 0, "opaque_bytes": 0, "hits": [], "id_hits": [], "test_id_hits": 0,
         "row_hits": [], "row_test_hits": 0, "row_files": 0, "errors": [], "missing": root is None}
    found, test_found, row_hits, row_test = set(), set(), set(), set()
    if root:
        for d, _, fs in os.walk(root):
            for fn in fs:
                p = os.path.join(d, fn)
                try:
                    sz = os.path.getsize(p)
                except OSError:
                    continue
                r["files"] += 1
                r["bytes"] += sz
                if fn.lower().endswith(OPAQUE):
                    r["opaque_bytes"] += sz
                if sz > MAX:
                    r["errors"].append("%s: %d bytes, not read" % (p[len(root):], sz))
                    continue
                try:
                    scan_bytes(p, found, test_found)
                    if fn.lower().endswith(TABLE) and scan_rows(p, row_hits, row_test):
                        r["row_files"] += 1
                    r["read_bytes"] += sz
                except Exception as e:
                    if len(r["errors"]) < 20:
                        r["errors"].append("%s: %s" % (p[len(root):], str(e)[:120]))
    r["hits"] = sorted({u for u, _ in found})
    r["id_hits"] = sorted({u for u, own in found if own and u in HOLD})
    r["test_id_hits"] = len(test_found)
    r["row_hits"] = sorted(row_hits)
    r["row_test_hits"] = len(row_test)
    out[ref] = r
    print("leakscan", ref, "files", r["files"], "hits", len(r["hits"]), "id_hits", len(r["id_hits"]), "test_ids", r["test_id_hits"],
          "row_hits", len(r["row_hits"]), "row_test", r["row_test_hits"])
json.dump(out, open("/kaggle/working/hk_leakscan.json", "w"))
print("HK_LEAKSCAN_DONE")
