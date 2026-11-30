"""Runs on a Colab VM, started in the background by the harness (docs/colab.md).

It makes the VM look like a Kaggle kernel, then runs the job's main.py:

1. The Kaggle token (uploaded to /content/hk/kaggle.json) moves to tmpfs (/dev/shm/hk, mode 600)
   and the uploaded copy is deleted.
2. A child process installs the kaggle CLI if needed and downloads the job's sources into
   /kaggle/input/<slug> (also /kaggle/input/competitions/<slug> for the competition), as a
   Kaggle kernel would see them attached.
3. The token directory is deleted before any job code runs.
4. main.py runs under `timeout`, as an unprivileged user when one can be made, with cwd
   /kaggle/working and HK_INPUT_DIR / HK_WORK_DIR set; stdout+stderr go to hk.log.
5. hk.done records the exit code; hk_env.json the environment (python, torch, GPU).

Reads /content/hk/job.json: {"competition": slug|None, "datasets": [ref], "kernels": [ref],
"timeout_s": int, "pip": [pkg]}. Never prints the token.
"""
import json
import os
import shutil
import subprocess
import sys
import time

HK = "/content/hk"
SHM = "/dev/shm/hk"
INPUT = "/kaggle/input"
WORK = "/kaggle/working"


def log(msg):
    print("[hk-bootstrap] %s" % msg, flush=True)


def secure_token():
    os.makedirs(SHM, mode=0o700, exist_ok=True)
    src = os.path.join(HK, "kaggle.json")
    dst = os.path.join(SHM, "kaggle.json")
    if os.path.exists(src):
        shutil.copyfile(src, dst)
        os.chmod(dst, 0o600)
        os.remove(src)
    return os.path.exists(dst)


def fetch(job):
    """Downloads in a child process that exits (no long-lived process holds the token)."""
    env = dict(os.environ, KAGGLE_CONFIG_DIR=SHM)
    script = r'''
import json, os, subprocess, sys, zipfile
job = json.load(open(sys.argv[1]))
def sh(*a):
    r = subprocess.run(list(a), capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit("%s failed: %s" % (" ".join(a[:3]), (r.stderr or r.stdout)[-800:]))
try:
    import kaggle  # noqa: F401
except Exception:
    sh(sys.executable, "-m", "pip", "install", "-q", "kaggle")
def unzip_all(d):
    for f in os.listdir(d):
        if f.endswith(".zip"):
            p = os.path.join(d, f)
            zipfile.ZipFile(p).extractall(d)
            os.remove(p)
c = job.get("competition")
if c:
    d = os.path.join("/kaggle/input", c)
    os.makedirs(d, exist_ok=True)
    sh("kaggle", "competitions", "download", "-c", c, "-p", d, "-q")
    unzip_all(d)
    os.makedirs("/kaggle/input/competitions", exist_ok=True)
    link = os.path.join("/kaggle/input/competitions", c)
    if not os.path.exists(link):
        os.symlink(d, link)
for ref in job.get("datasets") or []:
    d = os.path.join("/kaggle/input", ref.split("/", 1)[1])
    os.makedirs(d, exist_ok=True)
    sh("kaggle", "datasets", "download", "-d", ref, "-p", d, "--unzip", "-q")
for ref in job.get("kernels") or []:
    d = os.path.join("/kaggle/input", ref.split("/", 1)[1])
    os.makedirs(d, exist_ok=True)
    sh("kaggle", "kernels", "output", ref, "-p", d, "-q")
'''
    path = os.path.join(HK, "fetch.py")
    with open(path, "w") as f:
        f.write(script)
    r = subprocess.run([sys.executable, path, os.path.join(HK, "job.json")], env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError("input download failed: %s" % (r.stderr or r.stdout)[-1500:])


def pip_install(pkgs):
    for p in pkgs or []:
        mod = p.split("==")[0].split(">=")[0].replace("-", "_")
        try:
            __import__(mod)
        except Exception:
            subprocess.run([sys.executable, "-m", "pip", "install", "-q", p], capture_output=True)


def env_record():
    e = {"python": sys.version.split()[0], "platform": "colab"}
    try:
        import torch
        e["torch"] = torch.__version__
        e["cuda"] = torch.cuda.is_available()
        if torch.cuda.is_available():
            e["gpu"] = torch.cuda.get_device_name(0)
    except Exception:
        pass
    try:
        e["mem_gb"] = round(os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") / 1e9, 1)
        e["cpus"] = os.cpu_count()
    except Exception:
        pass
    return e


def runner_prefix():
    """Run job code as an unprivileged user when one can be made (root files stay out of reach)."""
    try:
        if subprocess.run(["id", "-u", "hkrun"], capture_output=True).returncode != 0:
            subprocess.run(["useradd", "-M", "-s", "/bin/bash", "hkrun"], capture_output=True, check=True)
        for d in (INPUT, WORK):
            subprocess.run(["chown", "-R", "hkrun", d], capture_output=True)
        if shutil.which("runuser"):
            return ["runuser", "-u", "hkrun", "--"]
    except Exception:
        pass
    return []


def main():
    t0 = time.time()
    os.makedirs(WORK, exist_ok=True)
    os.makedirs(INPUT, exist_ok=True)
    done = {"exit": None, "error": None}
    try:
        job = json.load(open(os.path.join(HK, "job.json")))
        try:
            if not secure_token():
                log("no Kaggle token uploaded; only public inputs")
            fetch(job)
        finally:
            shutil.rmtree(SHM, ignore_errors=True)
            try:
                os.remove(os.path.join(HK, "kaggle.json"))
            except FileNotFoundError:
                pass
        pip_install(job.get("pip"))
        with open(os.path.join(WORK, "hk_env.json"), "w") as f:
            json.dump(env_record(), f)
        shutil.copyfile(os.path.join(HK, "main.py"), os.path.join(WORK, "main.py"))
        env = dict(os.environ, HK_INPUT_DIR=INPUT, HK_WORK_DIR=WORK, HOME=WORK)
        env.pop("KAGGLE_CONFIG_DIR", None)
        cmd = runner_prefix() + ["timeout", "-k", "60", str(int(job.get("timeout_s", 3600))), sys.executable, os.path.join(WORK, "main.py")]
        with open(os.path.join(WORK, "hk.log"), "ab") as out:
            r = subprocess.run(cmd, cwd=WORK, env=env, stdout=out, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        done["exit"] = r.returncode
    except BaseException as e:
        done["error"] = ("%s: %s" % (type(e).__name__, e))[-2000:]
    done["elapsed_s"] = round(time.time() - t0, 1)
    with open(os.path.join(WORK, "hk.done.tmp"), "w") as f:
        json.dump(done, f)
    os.replace(os.path.join(WORK, "hk.done.tmp"), os.path.join(WORK, "hk.done"))


if __name__ == "__main__":
    main()
