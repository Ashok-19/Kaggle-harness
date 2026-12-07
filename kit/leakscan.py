# Leak scan (harness kernel, CPU, no internet): which holdout units' answer keys appear inside
# the mounted public inputs. Config is prepended as HK_LEAK = {...} by the harness:
#   mounts: {ref: [candidate mount paths]}
#   keys:   {token: [uid, ...]}   answer keys (uids and unique label strings) of holdout units
#   uids:   [uid, ...]            the holdout units (their own ids are keys too)
#   max_file_bytes: int
# Writes hk_leakscan.json: {ref: {files, bytes, read_bytes, opaque_bytes, hits: [uid], id_hits: [uid], missing}}.
import gzip, io, json, os, re, zipfile

CFG = HK_LEAK  # noqa: F821 (prepended by the harness)
TOK = re.compile(rb"[A-Za-z0-9_]{8,}")
KEYS = {k.encode(): v for k, v in CFG["keys"].items()}
UIDS = set(CFG["uids"])
MAX = int(CFG.get("max_file_bytes", 4 << 30))
# Model weights and other numeric blobs: scanned as raw bytes too, but no hit there proves little.
OPAQUE = (".pt", ".pth", ".bin", ".safetensors", ".onnx", ".h5", ".hdf5", ".ckpt", ".tflite", ".pb",
          ".cbm", ".model", ".npy", ".pkl", ".pickle", ".joblib", ".msgpack", ".keras", ".xgb", ".ubj")
CHUNK = 64 << 20


def scan_stream(f, found):
    tail = b""
    while True:
        b = f.read(CHUNK)
        if not b:
            break
        buf = tail + b
        # Keep the last partial token for the next chunk.
        cut = len(buf)
        m = re.search(rb"[A-Za-z0-9_]*$", buf)
        if m and m.start() > 0:
            cut = m.start()
        for t in TOK.findall(buf[:cut]):
            u = KEYS.get(t)
            if u:
                found.update((x, t == x.encode()) for x in u)
        tail = buf[cut:]
    for t in TOK.findall(tail):
        u = KEYS.get(t)
        if u:
            found.update((x, t == x.encode()) for x in u)


def scan_parquet(path, found):
    import pyarrow.parquet as pq
    pf = pq.ParquetFile(path)
    for i in range(pf.num_row_groups):
        tb = pf.read_row_group(i)
        for col in tb.columns:
            if str(col.type) in ("string", "large_string"):
                data = "\n".join(x for x in col.to_pylist() if x).encode("utf-8", "ignore")
                scan_stream(io.BytesIO(data), found)


def scan_file(path, found):
    low = path.lower()
    if low.endswith(".parquet"):
        scan_parquet(path, found)
    elif low.endswith(".gz"):
        with gzip.open(path, "rb") as f:
            scan_stream(f, found)
    elif low.endswith(".zip") or low.endswith(".npz"):
        with zipfile.ZipFile(path) as z:
            for n in z.namelist():
                with z.open(n) as f:
                    scan_stream(f, found)
    else:
        with open(path, "rb") as f:
            scan_stream(f, found)


out = {}
for ref, cands in CFG["mounts"].items():
    root = next((p for p in cands if os.path.isdir(p)), None)
    r = {"files": 0, "bytes": 0, "read_bytes": 0, "opaque_bytes": 0, "hits": [], "id_hits": [], "errors": [], "missing": root is None}
    found = set()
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
                    scan_file(p, found)
                    r["read_bytes"] += sz
                except Exception as e:  # unreadable format: counted as not read
                    if len(r["errors"]) < 20:
                        r["errors"].append("%s: %s" % (p[len(root):], str(e)[:120]))
    r["hits"] = sorted({u for u, _ in found})
    r["id_hits"] = sorted({u for u, own in found if own and u in UIDS})
    out[ref] = r
    print("leakscan", ref, "files", r["files"], "bytes", r["bytes"], "hits", len(r["hits"]), "id_hits", len(r["id_hits"]))
json.dump(out, open("/kaggle/working/hk_leakscan.json", "w"))
print("HK_LEAKSCAN_DONE")
