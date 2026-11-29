//! The adaptive controller's sampler (docs/adaptive-compute.md §1.2): a handful of small file
//! reads turned into one [`Sample`] of what the *user* is using. Nearly free: about eight files
//! per 2 s tick while local workers run, nothing at all while the harness is idle.
//!
//! Roots come from `HK_PROC_ROOT` (default `/proc`) and `HK_CGROUP_ROOT` (default
//! `/sys/fs/cgroup`), like `HK_POWER_SUPPLY`, so tests point them at fixture directories.

use std::path::{Path, PathBuf};

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;

/// Where the sampler reads from.
#[derive(Clone, Debug)]
pub struct Roots {
    pub proc_: PathBuf,
    pub cgroup: PathBuf,
    pub uid: u32,
    /// The harness slice's cgroup path relative to `cgroup`.
    pub slice_rel: PathBuf,
    /// `/sys/bus/pci/devices` (the dGPU's runtime power state).
    pub pci: PathBuf,
}

impl Roots {
    pub fn real() -> Roots {
        let uid = unsafe { libc::getuid() };
        Roots {
            proc_: std::env::var_os("HK_PROC_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/proc")),
            cgroup: std::env::var_os("HK_CGROUP_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup")),
            uid,
            slice_rel: crate::paths::slice_rel(uid, &crate::paths::hk_slice()),
            pci: PathBuf::from("/sys/bus/pci/devices"),
        }
    }

    pub fn slice(&self) -> PathBuf {
        self.cgroup.join(&self.slice_rel)
    }

    fn user_slice(&self) -> PathBuf {
        self.cgroup.join(format!("user.slice/user-{}.slice", self.uid))
    }

    /// The cgroups whose stall the user feels: their login session scopes (terminal, browser on
    /// X11/XFCE, F3) and the user manager's `app.slice` (GNOME-style app scopes). Discovered by
    /// listing, never hard-coded (pitfall 10).
    pub fn user_cgroups(&self) -> Vec<PathBuf> {
        let mut v = vec![];
        if let Ok(rd) = std::fs::read_dir(self.user_slice()) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("session-") && n.ends_with(".scope") {
                    v.push(e.path());
                }
            }
        }
        v.sort();
        v.push(self.user_slice().join(format!("user@{}.service/app.slice", self.uid)));
        v
    }
}

/// One PSI line pair. `full` is absent on older kernels (and for cpu at the host level).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Psi {
    pub some_avg10: f64,
    pub some_total: u64,
    pub full_avg10: f64,
    pub full_total: u64,
}

/// Parse a pressure file (`some avg10=.. avg60=.. avg300=.. total=..` and optionally `full ...`).
/// Malformed lines are skipped; None when there is no `some` line.
pub fn parse_psi(s: &str) -> Option<Psi> {
    let mut p = Psi::default();
    let mut seen = false;
    for line in s.lines() {
        let mut it = line.split_whitespace();
        let kind = it.next();
        let (mut avg10, mut total) = (None, None);
        for kv in it {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "avg10" => avg10 = v.parse::<f64>().ok(),
                    "total" => total = v.parse::<u64>().ok(),
                    _ => {}
                }
            }
        }
        let (Some(a), Some(t)) = (avg10, total) else { continue };
        match kind {
            Some("some") => {
                p.some_avg10 = a;
                p.some_total = t;
                seen = true;
            }
            Some("full") => {
                p.full_avg10 = a;
                p.full_total = t;
            }
            _ => {}
        }
    }
    seen.then_some(p)
}

/// (MemAvailable, SwapFree) in bytes.
pub fn parse_meminfo(s: &str) -> (u64, u64) {
    let get = |key: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|r| r.trim().trim_end_matches("kB").trim().parse::<u64>().ok()))
            .map(|kb| kb * 1024)
            .unwrap_or(0)
    };
    (get("MemAvailable:"), get("SwapFree:"))
}

/// The aggregate `cpu` line of `/proc/stat`: (busy jiffies, logical CPUs). Busy excludes idle
/// and iowait.
pub fn parse_proc_stat(s: &str) -> Option<(u64, u32)> {
    let mut busy = None;
    let mut n = 0u32;
    for l in s.lines() {
        if let Some(rest) = l.strip_prefix("cpu ") {
            let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() < 4 {
                return None;
            }
            // user nice system idle iowait irq softirq steal ...
            let total: u64 = v.iter().take(8).sum();
            let idle = v[3] + v.get(4).copied().unwrap_or(0);
            busy = Some(total.saturating_sub(idle));
        } else if l.starts_with("cpu") && l.as_bytes().get(3).map(|b| b.is_ascii_digit()).unwrap_or(false) {
            n += 1;
        }
    }
    busy.map(|b| (b, n.max(1)))
}

/// `usage_usec` of a `cpu.stat`.
pub fn parse_cpu_stat(s: &str) -> Option<u64> {
    s.lines().find_map(|l| l.strip_prefix("usage_usec ").and_then(|v| v.trim().parse().ok()))
}

/// One key of a flat-keyed file such as `memory.stat`.
pub fn parse_flat(s: &str, key: &str) -> Option<u64> {
    s.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// Counters read at one instant (deltas between two of them make a [`Sample`]).
#[derive(Clone, Debug, Default)]
pub struct Raw {
    /// Seconds on the caller's clock.
    pub t: f64,
    pub busy_jiffies: u64,
    pub ncpu: u32,
    pub hk_usage_usec: u64,
    pub hk_mem: u64,
    pub mem_avail: u64,
    pub swap_free: u64,
    /// Max over the user's cgroups.
    pub user_mem_some_total: u64,
    pub user_mem_full_total: u64,
    pub user_cpu_some_avg10: f64,
    pub host_mem_full_total: u64,
    pub io_some_avg10: f64,
    pub psi_available: bool,
}

/// Read the counters (about eight small files).
pub fn read_raw(r: &Roots, t: f64) -> Raw {
    let (mem_avail, swap_free) = parse_meminfo(&read(&r.proc_.join("meminfo")));
    let (busy_jiffies, ncpu) = parse_proc_stat(&read(&r.proc_.join("stat"))).unwrap_or((0, 1));
    let slice = r.slice();
    let mut raw = Raw {
        t,
        busy_jiffies,
        ncpu,
        hk_usage_usec: parse_cpu_stat(&read(&slice.join("cpu.stat"))).unwrap_or(0),
        hk_mem: read(&slice.join("memory.current")).trim().parse().unwrap_or(0),
        mem_avail,
        swap_free,
        ..Default::default()
    };
    // The worst of the user's cgroups (session scopes, app.slice) is what the user feels.
    for cg in r.user_cgroups() {
        if let Some(p) = parse_psi(&read(&cg.join("memory.pressure"))) {
            raw.user_mem_some_total = raw.user_mem_some_total.max(p.some_total);
            raw.user_mem_full_total = raw.user_mem_full_total.max(p.full_total);
        }
        if let Some(p) = parse_psi(&read(&cg.join("cpu.pressure"))) {
            raw.user_cpu_some_avg10 = raw.user_cpu_some_avg10.max(p.some_avg10);
        }
    }
    if let Some(p) = parse_psi(&read(&r.proc_.join("pressure/memory"))) {
        raw.host_mem_full_total = p.full_total;
        raw.psi_available = true;
    }
    if let Some(p) = parse_psi(&read(&r.proc_.join("pressure/io"))) {
        raw.io_some_avg10 = p.some_avg10;
    }
    raw
}

/// GPU facts (only sampled when the dGPU is awake: F9).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuSample {
    pub total_mb: u64,
    pub used_mb: u64,
    /// The harness's own processes' VRAM.
    pub hk_mb: u64,
    /// total used − harness (graphics-only clients included, pitfall 7).
    pub user_mb: u64,
}

/// What the controller decides on.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub t: f64,
    pub mem_avail: u64,
    pub swap_free: u64,
    /// Non-harness logical CPUs busy (F3: correct whatever the cgroup layout).
    pub user_cores: f64,
    pub ncpu: u32,
    /// `some avg10` of the user's cgroups' cpu.pressure, percent.
    pub user_cpu_psi: f64,
    /// Share of the interval the user's cgroups stalled on memory (Δtotal / Δt), percent.
    pub user_mem_some: f64,
    pub user_mem_full: f64,
    pub host_mem_full: f64,
    pub io_psi: f64,
    pub hk_mem: u64,
    /// Harness CPU use over the interval, logical CPUs.
    pub hk_cores: f64,
    /// The host memory `full` trigger fired twice within 4 s (set by the task).
    pub full_burst: bool,
    pub gpu: Option<GpuSample>,
}

/// Deltas between two reads (USER_HZ = 100 jiffies per second). Pure.
pub fn sample_from(prev: &Raw, cur: &Raw) -> Sample {
    let dt = (cur.t - prev.t).max(0.001);
    let busy = cur.busy_jiffies.saturating_sub(prev.busy_jiffies) as f64 / 100.0 / dt;
    let hk = cur.hk_usage_usec.saturating_sub(prev.hk_usage_usec) as f64 / 1e6 / dt;
    let pct = |a: u64, b: u64| (a.saturating_sub(b) as f64 / (dt * 1e6) * 100.0).min(100.0);
    Sample {
        t: cur.t,
        mem_avail: cur.mem_avail,
        swap_free: cur.swap_free,
        user_cores: (busy - hk).max(0.0),
        ncpu: cur.ncpu,
        user_cpu_psi: cur.user_cpu_some_avg10,
        user_mem_some: pct(cur.user_mem_some_total, prev.user_mem_some_total),
        user_mem_full: pct(cur.user_mem_full_total, prev.user_mem_full_total),
        host_mem_full: pct(cur.host_mem_full_total, prev.host_mem_full_total),
        io_psi: cur.io_some_avg10,
        hk_mem: cur.hk_mem,
        hk_cores: hk.max(0.0),
        full_burst: false,
        gpu: None,
    }
}

// ---------- GPU (gate every query on the runtime power state: nvidia-smi wakes the dGPU) ----------

/// The NVIDIA dGPU's `power/runtime_status` ("active", "suspended", ...), if there is one.
pub fn gpu_runtime_status(pci: &Path) -> Option<String> {
    let rd = std::fs::read_dir(pci).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        let vendor = read(&p.join("vendor"));
        let class = read(&p.join("class"));
        if vendor.trim() == "0x10de" && class.trim().starts_with("0x03") {
            return Some(read(&p.join("power/runtime_status")).trim().to_string());
        }
    }
    None
}

/// Is it safe (free) to ask nvidia-smi now? Only when the dGPU is already awake (or the state
/// is unknown, e.g. a desktop without runtime PM).
pub fn gpu_awake(pci: &Path) -> bool {
    !matches!(gpu_runtime_status(pci).as_deref(), Some("suspended") | Some("suspending"))
}

/// (total, used) MiB from `nvidia-smi --query-gpu`.
pub async fn gpu_totals() -> Option<(u64, u64)> {
    let out = tokio::process::Command::new("nvidia-smi").args(["--query-gpu=memory.total,memory.used", "--format=csv,noheader,nounits"]).output().await.ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let l = s.lines().next()?;
    let mut it = l.split(',').map(|x| x.trim().parse::<u64>().ok());
    Some((it.next()??, it.next()??))
}

/// A GPU sample: harness VRAM = the per-pid VRAM of pids in the harness slice (host pids).
pub async fn gpu_sample(r: &Roots) -> Option<GpuSample> {
    if !gpu_awake(&r.pci) {
        return None;
    }
    let (total, used) = gpu_totals().await?;
    let mut hk_pids = std::collections::BTreeSet::new();
    let mut stack = vec![r.slice()];
    while let Some(d) = stack.pop() {
        for p in read(&d.join("cgroup.procs")).lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            hk_pids.insert(p);
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            stack.extend(rd.flatten().filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)).map(|e| e.path()));
        }
    }
    let hk: u64 = crate::limits::gpu_mem_by_pid().await.into_iter().filter(|(p, _)| hk_pids.contains(p)).map(|(_, m)| m).sum();
    Some(GpuSample { total_mb: total, used_mb: used, hk_mb: hk, user_mb: used.saturating_sub(hk) })
}

// ---------- PSI triggers (unprivileged: 2 s windows, one fd each, F5) ----------

/// A registered PSI trigger on a pressure file, polled with POLLPRI through tokio.
pub struct PsiTrigger {
    fd: tokio::io::unix::AsyncFd<std::fs::File>,
}

impl PsiTrigger {
    /// `spec` like "full 50000 2000000". Fails (the caller keeps the 2 s tick) when PSI or
    /// unprivileged triggers are unavailable.
    pub fn open(path: &Path, spec: &str) -> std::io::Result<PsiTrigger> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        f.write_all(format!("{spec}\0").as_bytes())?;
        // SAFETY: `f` is an open file owned by the AsyncFd for its whole life; its raw fd stays
        // valid and refers to the same pressure file until the AsyncFd (and `f`) is dropped.
        let fd = unsafe { tokio::io::unix::AsyncFd::register_with_interest(f, tokio::io::Interest::PRIORITY) }.map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(PsiTrigger { fd })
    }

    /// Wait for the next event.
    pub async fn fired(&self) -> std::io::Result<()> {
        let mut g = self.fd.ready(tokio::io::Interest::PRIORITY).await?;
        g.clear_ready();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured on this laptop (kernel 6.8, 2026-11-29).
    const PSI_MEM: &str = "some avg10=0.31 avg60=0.12 avg300=0.04 total=9817264\nfull avg10=0.10 avg60=0.03 avg300=0.01 total=4120112\n";
    const PSI_CPU_HOST: &str = "some avg10=3.18 avg60=2.44 avg300=1.97 total=1182736451\n";
    const MEMINFO: &str = "MemTotal:       16150564 kB\nMemFree:          612340 kB\nMemAvailable:    4928112 kB\nBuffers:          120004 kB\nSwapTotal:       2097148 kB\nSwapFree:              0 kB\n";
    const STAT: &str = "cpu  4705 356 584 3699 23 23 0 0 0 0\ncpu0 1393 32 192 900 3 3 0 0 0 0\ncpu1 1310 58 136 950 6 6 0 0 0 0\nintr 114930548\nctxt 1990473\n";

    #[test]
    fn parse_fixtures() {
        let p = parse_psi(PSI_MEM).unwrap();
        assert_eq!((p.some_avg10, p.some_total, p.full_avg10, p.full_total), (0.31, 9817264, 0.10, 4120112));
        // No `full` line (older kernels, host cpu): full stays 0.
        let c = parse_psi(PSI_CPU_HOST).unwrap();
        assert_eq!((c.some_total, c.full_total), (1182736451, 0));
        // Malformed lines are skipped; no `some` at all is None.
        assert!(parse_psi("garbage\nfull avg10=x total=1\n").is_none());
        assert_eq!(parse_psi("some avg10=1.5 total=nope\nsome avg10=2.0 avg60=0 avg300=0 total=7\n").unwrap().some_total, 7);
        assert_eq!(parse_meminfo(MEMINFO), (4928112 * 1024, 0));
        assert_eq!(parse_meminfo("junk"), (0, 0));
        let (busy, n) = parse_proc_stat(STAT).unwrap();
        assert_eq!(n, 2);
        assert_eq!(busy, 4705 + 356 + 584 + 23 + 0 + 0);
        assert!(parse_proc_stat("cpu 1 2\n").is_none());
        assert_eq!(parse_cpu_stat("usage_usec 123\nuser_usec 100\n"), Some(123));
        assert_eq!(parse_flat("anon 5\nfile 4096\n", "file"), Some(4096));
    }

    #[test]
    fn deltas_subtract_the_harness() {
        let a = Raw { t: 0.0, busy_jiffies: 1000, ncpu: 16, hk_usage_usec: 0, user_mem_some_total: 0, ..Default::default() };
        // 2 s: 10 logical CPUs busy in total, 3 of them the harness; the user stalled 200 ms.
        let b = Raw { t: 2.0, busy_jiffies: 1000 + 2000, ncpu: 16, hk_usage_usec: 6_000_000, user_mem_some_total: 200_000, ..Default::default() };
        let s = sample_from(&a, &b);
        assert!((s.user_cores - 7.0).abs() < 1e-9, "{}", s.user_cores);
        assert!((s.hk_cores - 3.0).abs() < 1e-9);
        assert!((s.user_mem_some - 10.0).abs() < 1e-9);
    }

    #[test]
    fn gpu_power_gate() {
        let d = tempfile::tempdir().unwrap();
        assert!(gpu_awake(d.path()), "no NVIDIA device: no gate");
        let g = d.path().join("0000:01:00.0");
        std::fs::create_dir_all(g.join("power")).unwrap();
        std::fs::write(g.join("vendor"), "0x10de\n").unwrap();
        std::fs::write(g.join("class"), "0x030200\n").unwrap();
        std::fs::write(g.join("power/runtime_status"), "suspended\n").unwrap();
        assert!(!gpu_awake(d.path()), "a suspended dGPU is never woken by nvidia-smi");
        std::fs::write(g.join("power/runtime_status"), "active\n").unwrap();
        assert!(gpu_awake(d.path()));
    }
}
