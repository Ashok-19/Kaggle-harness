//! `hk-app --bench startup|idle|scroll|tscroll|type`: frame timing for the performance gate
//! (docs/app-plan.md).
//!
//! A root wrapper ([`Probe`]) counts drawn frames and stamps the first one. `startup` prints the
//! time from `main` to the end of the first draw; `idle` waits for the window to settle, then
//! counts frames and process CPU over `HK_BENCH_SECS` (default 60). `scroll` and `tscroll`
//! scroll the ledger pane / the transcript by themselves, one step per frame (no outside input:
//! the transcript gets in-process wheel events through [`AutoScroll`]); `type` types into the
//! composer by itself every 90 ms and times each keystroke's message to the end of its frame.
//! Each prints one `BENCH {json}` line and exits.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{mouse, Element, Event, Length, Rectangle, Size, Vector};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static T_MAIN: OnceLock<Instant> = OnceLock::new();
static FIRST_DRAW_US: AtomicU64 = AtomicU64::new(0);
pub static FRAMES: AtomicU64 = AtomicU64::new(0);

pub fn init() {
    let _ = T_MAIN.set(Instant::now());
}

// ---- scroll bench (M8: a 10k-row ledger within the 6.9 ms frame budget) ----

static MODE: OnceLock<String> = OnceLock::new();
static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// (mono ns of the last frame begin, thread CPU ns then, per-frame CPU ns, intervals ns)
static SCROLL: std::sync::Mutex<(u64, u64, Vec<u64>, Vec<u64>)> = std::sync::Mutex::new((0, 0, Vec::new(), Vec::new()));

/// The bench mode (`--bench scroll` …), or "" when not benchmarking.
pub fn mode() -> &'static str {
    MODE.get().map(|s| s.as_str()).unwrap_or("")
}

fn clock_ns(id: libc::clockid_t) -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// A frame begins (RedrawRequested reached the root): frame CPU is the main thread's CPU time
/// between consecutive frame begins, as in the toolkit spike (event handling, view, layout,
/// draw and present submission; blocking waits excluded).
fn frame_begin() {
    if !RECORDING.load(Ordering::Relaxed) {
        return;
    }
    let (now, cpu) = (clock_ns(libc::CLOCK_MONOTONIC), clock_ns(libc::CLOCK_THREAD_CPUTIME_ID));
    let mut g = SCROLL.lock().unwrap();
    if g.0 != 0 {
        let (iv, c) = (now - g.0, cpu - g.1);
        g.2.push(c);
        g.3.push(iv);
    }
    g.0 = now;
    g.1 = cpu;
}

fn pct(v: &[u64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[(((p / 100.0) * (s.len() - 1) as f64).round() as usize).min(s.len() - 1)] as f64 / 1e6
}

fn since_main() -> Duration {
    T_MAIN.get().map(|t| t.elapsed()).unwrap_or_default()
}

// ---- type bench: a keystroke's message → the end of the frame that shows it ----

static KEY_T0: AtomicU64 = AtomicU64::new(0);
static KEY_LAT: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// The type bench sent a keystroke (its message is being handled now).
pub fn key_sent() {
    if RECORDING.load(Ordering::Relaxed) {
        KEY_T0.store(clock_ns(libc::CLOCK_MONOTONIC), Ordering::Relaxed);
    }
}

fn draw_done() {
    let t0 = KEY_T0.swap(0, Ordering::Relaxed);
    if t0 != 0 {
        KEY_LAT.lock().unwrap().push(clock_ns(libc::CLOCK_MONOTONIC).saturating_sub(t0));
    }
    FRAMES.fetch_add(1, Ordering::Relaxed);
    if FIRST_DRAW_US.load(Ordering::Relaxed) == 0 {
        FIRST_DRAW_US.store(since_main().as_micros().max(1) as u64, Ordering::Relaxed);
    }
}

/// Process CPU time (user + system) in ms, from /proc/self/stat.
pub fn proc_cpu_ms() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = s.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = after.split_whitespace().collect();
    let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let ut: f64 = f.get(11).and_then(|x| x.parse().ok()).unwrap_or(0.0);
    let st: f64 = f.get(12).and_then(|x| x.parse().ok()).unwrap_or(0.0);
    (ut + st) * 1000.0 / tick.max(1.0)
}

fn emit(j: serde_json::Value) -> ! {
    println!("BENCH {j}");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    unsafe { libc::_exit(0) }
}

pub fn start(mode: &str) {
    let _ = MODE.set(mode.to_string());
    let mode = mode.to_string();
    std::thread::spawn(move || {
        while FIRST_DRAW_US.load(Ordering::Relaxed) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let first_ms = FIRST_DRAW_US.load(Ordering::Relaxed) as f64 / 1000.0;
        match mode.as_str() {
            "startup" => emit(serde_json::json!({"mode": "startup", "main_to_first_draw_ms": first_ms})),
            "type" => {
                let settle = std::env::var("HK_BENCH_SETTLE").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
                std::thread::sleep(Duration::from_secs(settle));
                RECORDING.store(true, Ordering::Relaxed);
                let secs: u64 = std::env::var("HK_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
                std::thread::sleep(Duration::from_secs(secs));
                RECORDING.store(false, Ordering::Relaxed);
                let lat = KEY_LAT.lock().unwrap().clone();
                let g = SCROLL.lock().unwrap();
                emit(serde_json::json!({"mode": "type", "secs": secs, "keys": lat.len(),
                    "key_to_frame_ms": {"p50": pct(&lat, 50.0), "p95": pct(&lat, 95.0), "p99": pct(&lat, 99.0), "max": pct(&lat, 100.0)},
                    "frame_cpu_ms": {"p50": pct(&g.2, 50.0), "p99": pct(&g.2, 99.0), "max": pct(&g.2, 100.0)}, "frames": g.2.len()}))
            }
            "scroll" | "tscroll" => {
                // The ledger pane (scroll) or the transcript (tscroll) scrolls itself, one step
                // per frame, through HK_BENCH_ROWS rows / HK_BENCH_ITEMS items.
                let settle = std::env::var("HK_BENCH_SETTLE").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
                std::thread::sleep(Duration::from_secs(settle));
                RECORDING.store(true, Ordering::Relaxed);
                let secs: u64 = std::env::var("HK_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
                std::thread::sleep(Duration::from_secs(secs));
                RECORDING.store(false, Ordering::Relaxed);
                let g = SCROLL.lock().unwrap();
                let budget = 6_944_444u64;
                let over = g.2.iter().filter(|c| **c > budget).count();
                let n = g.2.len().max(1);
                let n_env = if mode == "scroll" { ("rows", "HK_BENCH_ROWS", 10_000) } else { ("items", "HK_BENCH_ITEMS", 3_000) };
                emit(serde_json::json!({"mode": mode, n_env.0: std::env::var(n_env.1).ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(n_env.2), "secs": secs, "frames": g.2.len(), "fps": g.2.len() as f64 / secs as f64,
                    "frame_cpu_ms": {"p50": pct(&g.2, 50.0), "p95": pct(&g.2, 95.0), "p99": pct(&g.2, 99.0), "max": pct(&g.2, 100.0)},
                    "interval_ms": {"p50": pct(&g.3, 50.0), "p99": pct(&g.3, 99.0)},
                    "over_budget_cpu_frames": over, "over_budget_per_1000": over as f64 * 1000.0 / n as f64}))
            }
            _ => {
                let settle = std::env::var("HK_BENCH_SETTLE").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
                std::thread::sleep(Duration::from_secs(settle));
                let secs: u64 = std::env::var("HK_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
                let (f0, c0) = (FRAMES.load(Ordering::Relaxed), proc_cpu_ms());
                std::thread::sleep(Duration::from_secs(secs));
                let (f1, c1) = (FRAMES.load(Ordering::Relaxed), proc_cpu_ms());
                emit(serde_json::json!({"mode": "idle", "main_to_first_draw_ms": first_ms, "idle_secs": secs, "frames": f1 - f0, "cpu_ms": c1 - c0, "cpu_ms_per_min": (c1 - c0) * 60.0 / secs as f64}))
            }
        }
    });
}

/// Root wrapper that counts drawn frames.
pub struct Probe<'a, M, T, R> {
    inner: Element<'a, M, T, R>,
}

impl<'a, M, T, R> Probe<'a, M, T, R> {
    pub fn new(inner: impl Into<Element<'a, M, T, R>>) -> Self {
        Probe { inner: inner.into() }
    }
}

impl<M, T, R: iced::advanced::Renderer> Widget<M, T, R> for Probe<'_, M, T, R> {
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, r: &R, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(&mut tree.children[0], r, limits)
    }
    fn draw(&self, tree: &Tree, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle) {
        self.inner.as_widget().draw(&tree.children[0], r, t, s, l, c, v);
        draw_done();
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }
    fn operate(&mut self, tree: &mut Tree, l: Layout<'_>, r: &R, op: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], l, r, op);
    }
    fn update(&mut self, tree: &mut Tree, e: &Event, l: Layout<'_>, c: mouse::Cursor, r: &R, cb: &mut dyn Clipboard, sh: &mut Shell<'_, M>, v: &Rectangle) {
        if let Event::Window(iced::window::Event::RedrawRequested(_)) = e {
            frame_begin();
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
    }
    fn mouse_interaction(&self, tree: &Tree, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle, r: &R) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(&tree.children[0], l, c, v, r)
    }
    fn overlay<'b>(&'b mut self, tree: &'b mut Tree, l: Layout<'b>, r: &R, v: &Rectangle, tr: Vector) -> Option<overlay::Element<'b, M, T, R>> {
        self.inner.as_widget_mut().overlay(&mut tree.children[0], l, r, v, tr)
    }
}

impl<'a, M: 'a, T: 'a, R: iced::advanced::Renderer + 'a> From<Probe<'a, M, T, R>> for Element<'a, M, T, R> {
    fn from(p: Probe<'a, M, T, R>) -> Self {
        Element::new(p)
    }
}

// ---- tscroll: the transcript scrolls itself through in-process wheel events ----

/// Wraps the transcript view: before each frame it hands the view a wheel event over its own
/// bounds (23 px, the ledger bench's step), flipping direction every `HK_BENCH_FLIP` frames
/// (default 600), and asks for the next frame. The real wheel path, no outside input.
pub struct AutoScroll<'a, M, T, R> {
    inner: Element<'a, M, T, R>,
}

pub fn autoscroll<'a, M, T, R>(inner: impl Into<Element<'a, M, T, R>>) -> AutoScroll<'a, M, T, R> {
    AutoScroll { inner: inner.into() }
}

static FLIP: AtomicU64 = AtomicU64::new(0);

impl<M, T, R: iced::advanced::Renderer> Widget<M, T, R> for AutoScroll<'_, M, T, R> {
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, r: &R, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(&mut tree.children[0], r, limits)
    }
    fn draw(&self, tree: &Tree, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle) {
        self.inner.as_widget().draw(&tree.children[0], r, t, s, l, c, v);
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }
    fn operate(&mut self, tree: &mut Tree, l: Layout<'_>, r: &R, op: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], l, r, op);
    }
    fn update(&mut self, tree: &mut Tree, e: &Event, l: Layout<'_>, c: mouse::Cursor, r: &R, cb: &mut dyn Clipboard, sh: &mut Shell<'_, M>, v: &Rectangle) {
        if let Event::Window(iced::window::Event::RedrawRequested(_)) = e {
            let flip: u64 = std::env::var("HK_BENCH_FLIP").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
            let n = FLIP.fetch_add(1, Ordering::Relaxed);
            let dir = if (n / flip.max(1)) % 2 == 0 { -1.0 } else { 1.0 };
            let b = l.bounds();
            let over = mouse::Cursor::Available(b.center());
            let wheel = Event::Mouse(mouse::Event::WheelScrolled { delta: mouse::ScrollDelta::Pixels { x: 0.0, y: dir * 23.0 } });
            self.inner.as_widget_mut().update(&mut tree.children[0], &wheel, l, over, r, cb, sh, v);
            sh.request_redraw();
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
    }
    fn mouse_interaction(&self, tree: &Tree, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle, r: &R) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(&tree.children[0], l, c, v, r)
    }
    fn overlay<'b>(&'b mut self, tree: &'b mut Tree, l: Layout<'b>, r: &R, v: &Rectangle, tr: Vector) -> Option<overlay::Element<'b, M, T, R>> {
        self.inner.as_widget_mut().overlay(&mut tree.children[0], l, r, v, tr)
    }
}

impl<'a, M: 'a, T: 'a, R: iced::advanced::Renderer + 'a> From<AutoScroll<'a, M, T, R>> for Element<'a, M, T, R> {
    fn from(p: AutoScroll<'a, M, T, R>) -> Self {
        Element::new(p)
    }
}

/// A synthetic transcript for `tscroll` (`HK_BENCH_ITEMS`, default 3000): the mix of a long
/// experimenter run (prose with code, tool lines, your messages, result cards).
pub fn synthetic_transcript(n: usize) -> Vec<hk_ui::ItemContent> {
    use hk_ui::{Card, Field, ItemContent, Tone};
    (0..n)
        .map(|i| match i % 7 {
            0 => ItemContent::Markdown(format!("**Step {i}.** The holdout gap is still large, so the next run keeps the *same split* and changes one thing: the family-size feature. See `features.py` and [the ledger](https://example.invalid/{i}).\n\n```python\ndef family_size(df):\n    return df.SibSp + df.Parch + 1  # run {i}\n```\n\nIf CV moves by less than 0.004 it is noise at 891 rows.")),
            1 | 4 => ItemContent::Tool { summary: format!("Bash · python train.py --seed {i} --folds 5"), detail: format!("fold 1 0.83{}\nfold 2 0.82{}\nmean 0.83", i % 10, (i + 3) % 10) },
            2 => ItemContent::Markdown(format!("Reading the error from run {i}: the scorer expects `PassengerId,Survived` with integer labels, and the submission had floats. Casting before writing fixes it; nothing else changes.")),
            3 => ItemContent::User(format!("Message {i}: keep the gender baseline as the fallback.")),
            5 => ItemContent::Card(Card { line: vec![(format!("e{:04}", i), Tone::Muted), ("Accepted".into(), Tone::Muted)], fields: vec![Field { label: "Holdout".into(), value: format!("0.8{:03}", i % 1000), tone: Tone::Normal }, Field { label: "Change".into(), value: "+0.004".into(), tone: Tone::Good }] }),
            _ => ItemContent::Markdown(format!("1. Target-encode the ticket prefix inside the folds\n2. Drop `Cabin` (77% missing)\n3. Rerun with seed {i}\n\n> The auditor flagged leakage in run {} before.", i.saturating_sub(7))),
        })
        .collect()
}
