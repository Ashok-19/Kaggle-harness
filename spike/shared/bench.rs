//! In-app instrumentation shared by both prototypes (included with #[path]).
//!
//! Frame model, identical for both toolkits:
//! - `frame_begin()` is called when the toolkit starts producing a frame
//!   (iced: RedrawRequested reaches the root probe widget; GPUI: root render()).
//! - `draw_end()` is called after the last element is drawn/painted, before present.
//! - frame CPU = main-thread CPU time between consecutive frame begins
//!   (event handling + view + layout + draw + present submission; blocking waits excluded).
//!
//! A watchdog thread ends each bench and prints one JSON line, so measuring never
//! wakes the UI loop.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const BUDGET_NS: u64 = 6_944_444; // 144 Hz

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    None,
    Startup,
    Scroll,
    Idle,
    Stream,
    Type,
}

pub fn mode() -> Mode {
    let args: Vec<String> = std::env::args().collect();
    let pos = args.iter().position(|a| a == "--bench");
    match pos.and_then(|p| args.get(p + 1)).map(|s| s.as_str()) {
        Some("startup") => Mode::Startup,
        Some("scroll") => Mode::Scroll,
        Some("idle") => Mode::Idle,
        Some("stream") => Mode::Stream,
        Some("type") => Mode::Type,
        Some(other) => panic!("unknown bench mode {other}"),
        None => Mode::None,
    }
}

pub fn bench_secs(default: u64) -> u64 {
    std::env::var("HK_BENCH_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn clock(id: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(id, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
pub fn mono_ns() -> u64 {
    clock(libc::CLOCK_MONOTONIC)
}
pub fn real_ns() -> u64 {
    clock(libc::CLOCK_REALTIME)
}
pub fn thread_cpu_ns() -> u64 {
    clock(libc::CLOCK_THREAD_CPUTIME_ID)
}
pub fn proc_cpu_ns() -> u64 {
    clock(libc::CLOCK_PROCESS_CPUTIME_ID)
}

pub fn mem_kb() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let get = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0u64)
    };
    (get("Rss:"), get("Pss:"))
}

/// Which Vulkan/GL driver libraries are mapped into this process.
pub fn gpu_libs() -> Vec<String> {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut v: Vec<String> = maps
        .lines()
        .filter_map(|l| l.split_whitespace().nth(5))
        .filter(|p| {
            p.contains("vulkan_") || p.contains("nvidia") || p.contains("radeonsi")
                || p.contains("libGLX_") || p.contains("libEGL_") || p.contains("dri/")
                || p.contains("lvp")
        })
        .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
        .collect();
    v.sort();
    v.dedup();
    v
}

pub fn pct(v: &[u64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let i = ((p / 100.0) * (s.len() - 1) as f64).round() as usize;
    s[i.min(s.len() - 1)] as f64 / 1e6
}

pub struct Rec {
    pub t_main: u64,
    pub frames: u64,
    pub first_begin: u64,
    pub first_draw_end: u64,
    pub second_begin: u64,
    last_begin: u64,
    last_begin_cpu: u64,
    cur_begin: u64,
    in_frame: bool,
    pub recording: bool,
    pub intervals: Vec<u64>,
    pub frame_cpu: Vec<u64>,
    pub frame_wall: Vec<u64>, // begin -> draw end
    pub begins: Vec<u64>,
    pub wheel: Vec<u64>,
    pub key_pending: Option<u64>,
    pub key_lat: Vec<u64>,
    pub append_ns: Vec<u64>,
    pub appends: u64,
    pub note: String,
}

pub static REC: Mutex<Rec> = Mutex::new(Rec {
    t_main: 0,
    frames: 0,
    first_begin: 0,
    first_draw_end: 0,
    second_begin: 0,
    last_begin: 0,
    last_begin_cpu: 0,
    cur_begin: 0,
    in_frame: false,
    recording: false,
    intervals: Vec::new(),
    frame_cpu: Vec::new(),
    frame_wall: Vec::new(),
    begins: Vec::new(),
    wheel: Vec::new(),
    key_pending: None,
    key_lat: Vec::new(),
    append_ns: Vec::new(),
    appends: 0,
    note: String::new(),
});
pub static FRAMES: AtomicU64 = AtomicU64::new(0);
pub static FIRST_FRAME_DONE: AtomicBool = AtomicBool::new(false);

pub fn init() {
    REC.lock().unwrap().t_main = mono_ns();
}

pub fn frame_begin() {
    let now = mono_ns();
    let cpu = thread_cpu_ns();
    let mut r = REC.lock().unwrap();
    if r.in_frame {
        return; // toolkit re-ran the begin hook within the same frame
    }
    r.in_frame = true;
    FRAMES.fetch_add(1, Ordering::Relaxed);
    r.frames += 1;
    if r.first_begin == 0 {
        r.first_begin = now;
    } else if r.second_begin == 0 {
        r.second_begin = now;
    }
    if r.recording && r.last_begin != 0 {
        let iv = now - r.last_begin;
        let c = cpu - r.last_begin_cpu;
        r.intervals.push(iv);
        r.frame_cpu.push(c);
        r.begins.push(now);
    }
    r.last_begin = now;
    r.last_begin_cpu = cpu;
    r.cur_begin = now;
}

pub fn draw_end() {
    let now = mono_ns();
    let mut r = REC.lock().unwrap();
    r.in_frame = false;
    if r.first_draw_end == 0 {
        r.first_draw_end = now;
        FIRST_FRAME_DONE.store(true, Ordering::Release);
    }
    if r.recording {
        let w = now - r.cur_begin;
        r.frame_wall.push(w);
    }
    if let Some(k) = r.key_pending.take() {
        r.key_lat.push(now - k);
    }
}

/// For toolkits that report a frame after the fact (Rune's `on_frame_encoded`): one call per
/// drawn frame, with the toolkit's own start→encode-done wall time.
pub fn frame_report(wall_ns: Option<u64>) {
    frame_begin();
    draw_end();
    if let Some(w) = wall_ns {
        let mut r = REC.lock().unwrap();
        if r.recording {
            if let Some(last) = r.frame_wall.last_mut() {
                *last = w;
            }
        }
    }
}

/// A key event that arrived at `ns` (monotonic), when the toolkit timestamps input itself.
pub fn on_key_at(ns: u64) {
    let mut r = REC.lock().unwrap();
    if r.recording && r.key_pending.is_none() {
        r.key_pending = Some(ns);
    }
}

pub fn on_wheel() {
    let now = mono_ns();
    let mut r = REC.lock().unwrap();
    if r.recording {
        r.wheel.push(now);
    }
}

pub fn on_key() {
    let now = mono_ns();
    let mut r = REC.lock().unwrap();
    if r.recording && r.key_pending.is_none() {
        r.key_pending = Some(now);
    }
}

pub fn on_append(ns: u64) {
    let mut r = REC.lock().unwrap();
    if r.recording {
        r.append_ns.push(ns);
        r.appends += 1;
    }
}

pub fn set_note(s: &str) {
    REC.lock().unwrap().note = s.to_string();
}

fn launcher_ms(t_mono: u64) -> Option<f64> {
    // HK_T0 = launcher realtime ns (date +%s%N). Convert a monotonic stamp to realtime.
    let t0: u64 = std::env::var("HK_T0").ok()?.parse().ok()?;
    let off = real_ns() as i128 - mono_ns() as i128;
    Some(((t_mono as i128 + off) - t0 as i128) as f64 / 1e6)
}

fn emit(toolkit: &str, mode: &str, mut j: serde_json::Value) -> ! {
    let (rss, pss) = mem_kb();
    j["toolkit"] = toolkit.into();
    j["mode"] = mode.into();
    j["rss_mb"] = (rss as f64 / 1024.0).into();
    j["pss_mb"] = (pss as f64 / 1024.0).into();
    j["gpu_libs"] = gpu_libs().into();
    j["note"] = REC.lock().unwrap().note.clone().into();
    println!("BENCH {}", j);
    use std::io::Write;
    std::io::stdout().flush().ok();
    unsafe { libc::_exit(0) }
}

/// Spawn the watchdog thread for the selected bench mode.
pub fn start(toolkit: &'static str, m: Mode) {
    if m == Mode::None {
        return;
    }
    std::thread::spawn(move || {
        // wait for first frame
        while !FIRST_FRAME_DONE.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        match m {
            Mode::Startup => {
                // upper bound: the next frame begin after the first (needs a second frame)
                let deadline = mono_ns() + 2_000_000_000;
                loop {
                    let r = REC.lock().unwrap();
                    if r.second_begin != 0 || mono_ns() > deadline {
                        break;
                    }
                    drop(r);
                    std::thread::sleep(Duration::from_micros(200));
                }
                let r = REC.lock().unwrap();
                let j = serde_json::json!({
                    "main_to_first_draw_ms": (r.first_draw_end - r.t_main) as f64 / 1e6,
                    "main_to_next_frame_ms": if r.second_begin > 0 {(r.second_begin - r.t_main) as f64 / 1e6} else {-1.0},
                    "launch_to_first_draw_ms": launcher_ms(r.first_draw_end),
                    "launch_to_main_ms": launcher_ms(r.t_main),
                });
                drop(r);
                emit(toolkit, "startup", j);
            }
            Mode::Idle => {
                std::thread::sleep(Duration::from_secs(2)); // settle
                let f0 = FRAMES.load(Ordering::Relaxed);
                let c0 = proc_cpu_ns();
                let secs = bench_secs(60);
                std::thread::sleep(Duration::from_secs(secs));
                let f1 = FRAMES.load(Ordering::Relaxed);
                let c1 = proc_cpu_ns();
                let j = serde_json::json!({
                    "idle_secs": secs,
                    "frames": f1 - f0,
                    "cpu_ms": (c1 - c0) as f64 / 1e6,
                    "cpu_ms_per_min": (c1 - c0) as f64 / 1e6 * 60.0 / secs as f64,
                });
                emit(toolkit, "idle", j);
            }
            Mode::Scroll | Mode::Stream | Mode::Type => {
                std::thread::sleep(Duration::from_millis(1500));
                {
                    REC.lock().unwrap().recording = true;
                }
                let c0 = proc_cpu_ns();
                let t0 = mono_ns();
                let secs = bench_secs(match m {
                    Mode::Stream => 30,
                    _ => 20,
                });
                std::thread::sleep(Duration::from_secs(secs));
                let c1 = proc_cpu_ns();
                let t1 = mono_ns();
                let mut r = REC.lock().unwrap();
                r.recording = false;
                let n = r.intervals.len().max(1) as u64;
                // dropped frame: gap > 1.5 vblank while input was pending at a vblank
                let mut dropped = 0u64;
                let mut gaps = 0u64;
                for (k, iv) in r.intervals.iter().enumerate() {
                    if *iv > BUDGET_NS * 3 / 2 {
                        gaps += 1;
                        let end = r.begins[k];
                        let start = end - iv;
                        let had_input = r.wheel.iter().any(|w| *w > start && *w + BUDGET_NS < end);
                        if had_input {
                            dropped += (iv / BUDGET_NS).saturating_sub(1).max(1);
                        }
                    }
                }
                let wheel_iv: Vec<u64> = r.wheel.windows(2).map(|w| w[1] - w[0]).collect();
                let cpu_ms = (c1 - c0) as f64 / 1e6;
                let j = serde_json::json!({
                    "secs": (t1 - t0) as f64 / 1e9,
                    "frames": r.intervals.len(),
                    "fps": r.intervals.len() as f64 / ((t1 - t0) as f64 / 1e9),
                    "frame_cpu_ms": {"p50": pct(&r.frame_cpu, 50.0), "p95": pct(&r.frame_cpu, 95.0), "p99": pct(&r.frame_cpu, 99.0), "max": pct(&r.frame_cpu, 100.0)},
                    "frame_wall_begin_to_draw_ms": {"p50": pct(&r.frame_wall, 50.0), "p99": pct(&r.frame_wall, 99.0), "max": pct(&r.frame_wall, 100.0)},
                    "interval_ms": {"p50": pct(&r.intervals, 50.0), "p99": pct(&r.intervals, 99.0), "max": pct(&r.intervals, 100.0)},
                    "over_budget_cpu_frames": r.frame_cpu.iter().filter(|c| **c > BUDGET_NS).count(),
                    "gaps_over_1_5_vblank": gaps,
                    "dropped_with_input_pending": dropped,
                    "dropped_per_1000": dropped as f64 * 1000.0 / n as f64,
                    "wheel_events": r.wheel.len(),
                    "wheel_interval_ms": {"p50": pct(&wheel_iv, 50.0), "p99": pct(&wheel_iv, 99.0)},
                    "proc_cpu_ms": cpu_ms,
                    "appends": r.appends,
                    "proc_cpu_ms_per_append": if r.appends > 0 { cpu_ms / r.appends as f64 } else { 0.0 },
                    "append_handler_ms": {"p50": pct(&r.append_ns, 50.0), "p99": pct(&r.append_ns, 99.0)},
                    "key_events_measured": r.key_lat.len(),
                    "key_to_draw_ms": {"p50": pct(&r.key_lat, 50.0), "p95": pct(&r.key_lat, 95.0), "p99": pct(&r.key_lat, 99.0), "max": pct(&r.key_lat, 100.0)},
                });
                drop(r);
                let name = match m { Mode::Scroll => "scroll", Mode::Stream => "stream", _ => "type" };
                emit(toolkit, name, j);
            }
            Mode::None => {}
        }
    });
}
