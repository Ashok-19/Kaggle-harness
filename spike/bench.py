#!/usr/bin/env python3
"""Drive the spike prototypes' --bench modes and collect external measurements.

usage: bench.py <binary> <startup|idle|scroll|stream|type|all> [--runs N] [--out file.jsonl]
Each run appends JSON lines to --out. Uses only xdotool, pidstat and /proc.
"""
import json, os, statistics, subprocess, sys, threading, time

def launch(binary, mode, env_extra=None):
    env = dict(os.environ)
    env["HK_T0"] = str(time.time_ns())
    env.update(env_extra or {})
    return subprocess.Popen([binary, "--bench", mode], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, text=True)

def geometry(wid):
    r = subprocess.run(["xdotool", "getwindowgeometry", "--shell", wid], capture_output=True, text=True)
    return dict(l.split("=", 1) for l in r.stdout.split())

def window_of(pid, timeout=15):
    """The largest visible window of pid (winit/GPUI may map helper windows first)."""
    t = time.time()
    while time.time() - t < timeout:
        r = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(pid)], capture_output=True, text=True)
        best = None
        for wid in r.stdout.split():
            g = geometry(wid)
            if g and int(g.get("WIDTH", 0)) > 1000:
                best = wid
        if best:
            return best
        time.sleep(0.1)
    return None

def bench_line(p, timeout=200):
    out, _ = p.communicate(timeout=timeout)
    for l in out.splitlines():
        if l.startswith("BENCH "):
            return json.loads(l[6:])
    return {"error": "no BENCH line", "stdout": out[-500:]}

def task_cpu_ns(pid):
    tot = 0
    try:
        for t in os.listdir(f"/proc/{pid}/task"):
            with open(f"/proc/{pid}/task/{t}/schedstat") as f:
                tot += int(f.read().split()[0])
    except (FileNotFoundError, ProcessLookupError):
        pass
    return tot

def smaps(pid):
    d = {}
    try:
        for l in open(f"/proc/{pid}/smaps_rollup"):
            k, *v = l.split()
            if k in ("Rss:", "Pss:", "Pss_Anon:", "Pss_File:", "Pss_Shmem:"):
                d[k[:-1].lower() + "_mb"] = int(v[0]) / 1024
    except (FileNotFoundError, ProcessLookupError):
        pass
    return d

def run_startup(binary, runs):
    res = []
    for i in range(runs + 2):
        r = bench_line(launch(binary, "startup"), 30)
        if i >= 2:  # 2 discarded warm-ups
            res.append(r)
    a = [r["main_to_first_draw_ms"] for r in res]
    b = [r["main_to_next_frame_ms"] for r in res]
    c = [r["launch_to_first_draw_ms"] for r in res]
    q = lambda v: sorted(v)[max(0, int(round(0.95 * (len(v) - 1))))]
    return {"mode": "startup", "runs": len(res),
            "main_to_first_draw_ms": {"p50": statistics.median(a), "p95": q(a)},
            "main_to_next_frame_ms": {"p50": statistics.median(b), "p95": q(b)},
            "launch_to_first_draw_ms": {"p50": statistics.median(c), "p95": q(c)},
            "gpu_libs": res[-1].get("gpu_libs")}

def run_idle(binary, secs=60):
    p = launch(binary, "idle", {"HK_BENCH_SECS": str(secs)})
    window_of(p.pid)
    time.sleep(2.2)
    c0 = task_cpu_ns(p.pid)
    ps = subprocess.Popen(["pidstat", "-u", "-p", str(p.pid), str(secs - 2), "1"], stdout=subprocess.PIPE, text=True)
    time.sleep(secs - 4)
    c1 = task_cpu_ns(p.pid)
    mem = smaps(p.pid)
    r = bench_line(p)
    pso = ps.communicate()[0]
    avg = [l for l in pso.splitlines() if l.startswith("Average")]
    r["external"] = {"schedstat_cpu_ms_per_min": (c1 - c0) / 1e6 * 60 / (secs - 4), **mem,
                     "pidstat_avg": avg[-1] if avg else None}
    return r

def wheel(n, button, delay_ms):
    # real XTEST events at the pointer (click --window would send synthetic events)
    subprocess.run(["xdotool", "click", "--repeat", str(n), "--delay", str(delay_ms), button])

def run_scroll(binary, secs=20, delay_ms=7):
    p = launch(binary, "scroll", {"HK_BENCH_SECS": str(secs)})
    wid = window_of(p.pid)
    subprocess.run(["xdotool", "windowactivate", "--sync", wid], capture_output=True)
    g = geometry(wid)
    subprocess.run(["xdotool", "mousemove", str(int(g["X"]) + 883), str(int(g["Y"]) + 500)])
    time.sleep(1.0)
    n = int((secs + 2) * 1000 / delay_ms / 2)
    wheel(n, "5", delay_ms)  # down
    wheel(n, "4", delay_ms)  # up
    subprocess.run(["xdotool", "mousemove", "1919", "1079"])
    return bench_line(p)

def run_stream(binary, secs=30):
    p = launch(binary, "stream", {"HK_BENCH_SECS": str(secs)})
    window_of(p.pid)
    return bench_line(p)

def run_type(binary, secs=20):
    p = launch(binary, "type", {"HK_BENCH_SECS": str(secs)})
    wid = window_of(p.pid)
    subprocess.run(["xdotool", "windowactivate", "--sync", wid], capture_output=True)
    time.sleep(1.2)
    text = ("the strategist should try target encoding with five folds " * 6)[: int(secs * 1000 / 90)]
    subprocess.run(["xdotool", "type", "--delay", "90", text])
    return bench_line(p)

def main():
    binary, mode = sys.argv[1], sys.argv[2]
    runs = int(sys.argv[sys.argv.index("--runs") + 1]) if "--runs" in sys.argv else 20
    out = sys.argv[sys.argv.index("--out") + 1] if "--out" in sys.argv else None
    modes = ["startup", "idle", "scroll", "stream", "type"] if mode == "all" else [mode]
    for m in modes:
        r = {"startup": lambda: run_startup(binary, runs), "idle": run_idle, "scroll": lambda: run_scroll(binary),
             "stream": run_stream, "type": run_type}[m]
        r = r() if m in ("startup", "scroll") else r(binary)
        r["loadavg"] = open("/proc/loadavg").read().split()[:3]
        line = json.dumps(r)
        print(line, flush=True)
        if out:
            with open(out, "a") as f:
                f.write(line + "\n")

if __name__ == "__main__":
    main()
