# External data fetch kernel (xdata.rs). Runs on Kaggle with internet ON, CPU only.
# Downloads the approved URLs into /kaggle/working/data/, never runs anything it downloads,
# and writes hk_xdata_manifest.json last: no manifest (or ok=false) means the fetch failed.
import base64, hashlib, json, os, re, shutil, sys, tarfile, time, urllib.parse, urllib.request, zipfile

CFG = json.loads(base64.b64decode("__CFG_B64__").decode())
OUT = "/kaggle/working"
DATA = os.path.join(OUT, "data")
MAX_TOTAL = int(CFG["max_bytes"])
# Kaggle keeps at most about 500 output files: bigger archives stay packed.
MAX_FILES = 400
UA = "Mozilla/5.0 (compatible; dataset-fetch/1.0)"
man = {"ok": False, "name": CFG["name"], "files": [], "urls": [], "errors": [], "bytes": 0, "licence_text": ""}


def write_manifest():
    man["bytes"] = sum(f["bytes"] for f in man["files"])
    with open(os.path.join(OUT, "hk_xdata_manifest.json.tmp"), "w") as f:
        json.dump(man, f, indent=1)
    os.replace(os.path.join(OUT, "hk_xdata_manifest.json.tmp"), os.path.join(OUT, "hk_xdata_manifest.json"))


class HttpsOnly(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urllib.parse.urlparse(newurl).scheme != "https":
            raise ValueError("redirect to a non-https URL refused: " + newurl[:200])
        return super().redirect_request(req, fp, code, msg, headers, newurl)


OPENER = urllib.request.build_opener(HttpsOnly)


def safe_name(url, used):
    base = os.path.basename(urllib.parse.urlparse(url).path) or "download"
    base = re.sub(r"[^A-Za-z0-9._-]", "_", base)[:120].lstrip(".") or "download"
    name, i = base, 1
    while name in used:
        name, i = f"{i}_{base}", i + 1
    used.add(name)
    return name


def used_bytes():
    return sum(os.path.getsize(os.path.join(r, f)) for r, _d, fs in os.walk(DATA) for f in fs)


def fetch(url, dest):
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    h = hashlib.sha256()
    n = 0
    base = used_bytes()
    with OPENER.open(req, timeout=120) as r, open(dest, "wb") as f:
        final = r.geturl()
        while True:
            b = r.read(1 << 20)
            if not b:
                break
            n += len(b)
            if base + n > MAX_TOTAL:
                raise ValueError(f"over the size cap of {MAX_TOTAL} bytes")
            h.update(b)
            f.write(b)
    return final, n, h.hexdigest()


def inside(root, path):
    root = os.path.realpath(root)
    return os.path.realpath(path).startswith(root + os.sep)


def extract(path):
    """Unpack zip/tar archives next to themselves (zip-slip and size-bomb guarded), then drop
    the archive. Returns the error, or None."""
    d = path + "_x"
    try:
        if zipfile.is_zipfile(path):
            with zipfile.ZipFile(path) as z:
                total = sum(i.file_size for i in z.infolist())
                if used_bytes() + total > MAX_TOTAL or len(z.infolist()) > MAX_FILES:
                    return "archive too large to unpack within the cap; kept packed"
                for i in z.infolist():
                    if not inside(d, os.path.join(d, i.filename)):
                        return "unsafe path in archive; kept packed"
                z.extractall(d)
        elif tarfile.is_tarfile(path):
            with tarfile.open(path) as t:
                ms = t.getmembers()
                total = sum(m.size for m in ms if m.isfile())
                if used_bytes() + total > MAX_TOTAL or len(ms) > MAX_FILES:
                    return "archive too large to unpack within the cap; kept packed"
                for m in ms:
                    if m.issym() or m.islnk() or m.isdev() or not inside(d, os.path.join(d, m.name)):
                        return "unsafe member in archive; kept packed"
                t.extractall(d)
        else:
            return None
    except Exception as e:
        shutil.rmtree(d, ignore_errors=True)
        return f"unpack failed: {e}"[:300]
    os.remove(path)
    return None


def main():
    os.makedirs(DATA, exist_ok=True)
    used = set()
    t0 = time.time()
    for url in CFG["urls"]:
        name = safe_name(url, used)
        dest = os.path.join(DATA, name)
        for attempt in range(3):
            try:
                final, n, sha = fetch(url, dest)
                man["urls"].append({"url": url, "final": final, "file": name, "bytes": n, "sha256": sha})
                break
            except Exception as e:
                err = f"{url}: {e}"[:400]
                if attempt == 2 or "size cap" in str(e) or "non-https" in str(e):
                    man["errors"].append(err)
                    if os.path.exists(dest):
                        os.remove(dest)
                    break
                time.sleep(10 * (attempt + 1))
        if time.time() - t0 > CFG["deadline_s"]:
            man["errors"].append("stopped at the time limit")
            break
    if CFG.get("unpack", True):
        for u in man["urls"]:
            p = os.path.join(DATA, u["file"])
            if os.path.exists(p):
                e = extract(p)
                if e:
                    man["errors"].append(f"{u['file']}: {e}")
    lic = CFG.get("licence_url") or ""
    if lic.startswith("https://"):
        try:
            with OPENER.open(urllib.request.Request(lic, headers={"User-Agent": UA}), timeout=60) as r:
                man["licence_text"] = re.sub(r"<[^>]+>", " ", r.read(400_000).decode("utf-8", "replace"))
                man["licence_text"] = re.sub(r"\s+", " ", man["licence_text"])[:4000]
        except Exception as e:
            man["errors"].append(f"licence page: {e}"[:300])
    files = []
    for r, _d, fs in os.walk(DATA):
        for f in fs:
            p = os.path.join(r, f)
            files.append({"path": os.path.relpath(p, DATA), "bytes": os.path.getsize(p)})
    files.sort(key=lambda x: -x["bytes"])
    man["files"] = files
    man["n_files"] = len(files)
    man["ok"] = bool(files) and len(man["urls"]) == len(CFG["urls"])
    write_manifest()
    print("HK_XDATA", json.dumps({"ok": man["ok"], "bytes": sum(f["bytes"] for f in files), "errors": man["errors"][:5]}))


try:
    main()
except Exception as e:
    man["errors"].append(f"fetch crashed: {e}"[:400])
    write_manifest()
    print("HK_XDATA", json.dumps({"ok": False, "errors": man["errors"][:5]}))
    sys.exit(0)
