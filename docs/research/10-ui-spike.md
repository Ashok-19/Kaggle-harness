# 10. UI toolkit spike: GPUI vs iced vs Rune

Measured on 2026-11-28/29 on the target laptop, after the reboot. The pass/fail criteria come from the "Toolkit spike" table in [../app-plan.md](../app-plan.md). The layout and colour/type tokens come from [../app-design.md](../app-design.md). Rune was added as a third contender after the first two-way comparison. All three were built from the same fixture and measured with the same instrumentation.

**Verdict: no toolkit passes every row, so none wins outright. The closest, with the cheapest fixes, is Rune.**

| Toolkit | Pass | Fail |
|---|---|---|
| Rune | 5 rows: first frame, PSS (with the app's fonts bundled), typing, robustness, incremental build | 2 rows: scrolling p99, streaming |
| iced | 5 rows: first frame, PSS, idle, typing, incremental build | 3 rows: the same two, plus text selection under robustness |
| GPUI | 3 rows: typing, robustness, incremental build | 5 rows: first frame, PSS, idle, scrolling, streaming |

Rune's idle row is borderline: 5 of 7 runs met the budget.

Rune and iced fail scrolling and streaming by similar margins, and the fixes on our side are the same for both: the "tail item" for streaming and keeping first-time parse and shaping off the scroll path. Beyond those, iced is missing text selection outright, while Rune already has selection across messages and code blocks, AccessKit, and headless snapshot, tree and script testing. Estimated fix cost: about **4–7 dev-days for Rune** (part of it depends on Rune upstream) against **7–13 for iced**, details below. The main risk with Rune is that it is a pre-release engine, pinned to a git revision. The section "Recommendation" sets a gate and keeps iced as the fallback.

## Setup

| | |
|---|---|
| Machine | Ryzen 7 4800H (16 threads), 15 GiB RAM, AMD Renoir iGPU (RADV / radeonsi, Mesa 25.2.8) + RTX 3050 Mobile (PRIME on-demand), eDP 1920×1080 @ 144.00 Hz, XFCE/xfwm4 on X11, kernel 6.8.0-151 |
| System settings touched (all restored and checked) | `xfwm4 /general/use_compositing` was `false`; it was `true` only for the compositor-on runs. The AT-SPI `org.a11y.Status.IsEnabled` flag was `false`; it was `true` only for the AccessKit probes. |
| Background load | loadavg 1.5–4, up to 8 at times, from unrelated user processes. One of them is a niced pytest that uses the NVIDIA GPU, so the dGPU was `active` for reasons unrelated to the spike. Where load changed a number, the load is given. The final scroll comparison ran all three toolkits back to back under the same load. |
| Prototypes | `spike/gpui-proto/`, `spike/iced-proto/` and `spike/rune-proto/`. Each is its own Cargo workspace, outside the `hk` workspace. They share `spike/shared/fixture.rs` (deterministic fixture) and `spike/shared/bench.rs` (instrumentation) through `#[path]`. Drivers: `spike/bench.py` for the runs and `spike/a11y_probe.py` for the AT-SPI tree. Raw JSON is in `spike/results/` and screenshots in `spike/screenshots/`. Target dirs are in the session scratchpad; `spike/*/target` is in `.gitignore`. |
| Layout (all three) | 60 px title bar with a segmented mode switch and pane labels. 380 px sidebar with nav, Pinned/Active/Finished/Hackathons groups, 14 competition rows at 45 px pitch, status dots, score, gap, gate badges, a selected `#404040` row and an account row. Centred 890 px transcript of **10 000 items**: assistant markdown with headings, lists, inline code and fenced code; right-aligned user bubbles; collapsed muted tool lines; bordered result cards. Activity line, `#303030` composer with a 16 px radius, and pickers underneath. 500 px right pane with a **1 000-row** virtual ledger. Every app-design.md dark token is used; Noto Sans 17 px on a 28 px line, DejaVu Sans Mono for code. |
| Bench flags | `--bench startup\|idle\|scroll\|stream\|type` prints one `BENCH {json}` line. A watchdog thread ends each run, so measuring never wakes the UI loop. Rune's own flags (`--snap`, `--tree`, `--script`) keep working alongside. |

### Versions and builds

| | GPUI | iced | Rune |
|---|---|---|---|
| Toolkit | `gpui-component =0.11.0` + `gpui-pre =0.3.14` (zed@f126950) + `gpui-pre-platform =0.3.14` with feature `x11`; renderer `gpui-pre-wgpu` | `iced =0.14.0` (widget 0.14.2, winit 0.14.1, wgpu 0.14.0); features `wgpu crisp thread-pool x11 markdown advanced tokio` | `rune` and `rune-kit` (feature `markdown`) from git at **`911058d72b96…`**, the revision opencode-rune pins, with its 8 `[patch.crates-io]` entries at the same revision (winit, sctk-adwaita, parley_engine, wgpu-hal, naga, accesskit_windows, accesskit_macos, accesskit_atspi_common). Features `accessibility tooling`; the defaults are off. |
| Renderer / text | wgpu 30.0.2, cosmic-text 0.19 | wgpu 27.0.1, cosmic-text 0.15 | wgpu 30.0.2 (patched hal/naga), parley 0.12 (patched), Rune's own taffy fork |
| Rust | **1.95.0** (rustup; 1.91 and 1.93 can't build it) | stable 1.91 | **1.99.1** (rustup; Rune and opencode-rune both pin it) |
| Crates in lockfile | 793 | 311 | 432 |
| Clean dev build | 135 s (-j12) | 52 s (-j12) | **214 s** (-j12). Largest rustc **3.1 GB** RSS; system memory in use peaked **+3.4 GB**. Uses opencode-rune's dev profile: dependencies at opt-level 1, the frame-hot crates at 3. |
| Clean optimised build | release (no LTO): see the incremental row | release (no LTO) | `release-quick` (no LTO, 16 codegen units): **208 s**, largest rustc 3.1 GB, system +3.6 GB. `release-thin` (thin LTO, -j8): **189 s**, largest rustc 2.8 GB, system +3.0 GB. The shipped fat-LTO `release` profile was **not run**: opencode-rune documents about 10 GB for one rustc and 25–60 min, and this laptop had about 7.5 GB of its 15 GB in use. |
| Binary | 369 MB (release, debug=1) | 105 MB (release, debug=1) | 46 MB (release-quick, no debuginfo; includes `tooling`) |

### GPU actually used

| | Defaults (`HK_ANY_GPU=1`) | Pinned (each prototype's default) |
|---|---|---|
| GPUI | AMD, via the compositor hint, but maps `libnvidia-*` and `libEGL_nvidia`; first frame about 2.1 s | AMD RADV RENOIR, Vulkan; maps `libvulkan_radeon` and `libEGL_mesa` only |
| iced | **RTX 3050**: iced_wgpu defaults to `HighPerformance` | AMD RADV RENOIR, Vulkan; maps `libvulkan_radeon` only |
| Rune | AMD ("lowest power" pick on X11), but opens `nvidia0` and maps the NVIDIA Vulkan and GL driver libraries while enumerating adapters | AMD RADV RENOIR, Vulkan, IntegratedGpu (`RUNE_GPU_LOG=1`); maps `libvulkan_radeon` only |

The pinning is environment defaults set at the top of `main()`:

- **All three:** `VK_DRIVER_FILES=…/radeon_icd.json` and `__EGL_VENDOR_LIBRARY_FILENAMES=…/50_mesa.json`.
- **iced also:** `WGPU_POWER_PREF=low` and `WGPU_BACKEND=vulkan`.
- **GPUI also:** `ZED_DEVICE_ID=0x1636`.
- **Rune and iced also:** `WINIT_X11_SCALE_FACTOR=1`. Both honour `Xft.dpi=106`, so without it they render 1.104× larger than GPUI.

Whether the dGPU stays runtime-suspended could not be checked from its power state, because an unrelated process kept it `active`. The check used instead is that no NVIDIA object is mapped.

## Method

- **First frame.** 2 discarded warm-up launches, then 20 runs. `HK_T0` is the launcher's realtime clock. Inside the app: from `main()` to the end of the first paint (lower bound) and to the start of the next frame (upper bound on first present). For Rune the lower bound is `FrameEncoded::at()` of the first drawn frame, which is later than the others' "paint end" because it includes encode and submit.
- **PSS/RSS.** `/proc/<pid>/smaps_rollup` after 60 s idle with 10k items. `smem` is not installed.
- **Idle.** In-app frame counter, plus process CPU over 60 s. Cross-checked with `/proc/<pid>/task/*/schedstat` and `pidstat`.
- **Frame cost.** Main-thread CPU time between consecutive frames: event handling, view, layout, paint/encode and present submission, excluding blocking waits.
  - iced: frame start is `RedrawRequested` reaching a root probe widget.
  - GPUI: frame start is the root `render()`.
  - Rune: each `Drawn` report from `App::on_frame_encoded`, with `started()`→`at()` as its wall time and `update_ms`/`encode_ms` as Rune's own split.
  - Also recorded: frames over the 6.94 ms budget, and "dropped" frames, meaning a gap longer than 1.5 vblanks while a wheel event was pending.
  - Not recorded: GPU time, because mangohud and vulkaninfo are missing.
- **Scrolling.** Real XTEST wheel events (`xdotool click --repeat --delay 7`, about 143 Hz) over the transcript for 20 s, half down and half up.
- **Streaming.** An in-app timer appends one markdown paragraph every 33 ms to the last item for 30 s, following the tail. Measured: CPU per append, and the handler alone.
- **Typing.** `xdotool type --delay 90` into the focused composer. Latency runs from the key event to the next paint; for Rune, from `Tx::input_time()` to the next encoded frame.
- **Selection.** An xdotool drag from a paragraph into a fenced code block, then Ctrl+C, then `xclip -o`; the clipboard was saved and restored. For Rune, also a headless `--script` drag checked through `--tree`, which marks selected text.
- **Suspend/resume.** Simulated with SIGSTOP for 10 s, then SIGCONT, then scrolling. A real system suspend was not done.
- **Compositor on.** The scroll and idle runs repeated with compositing on.
- **AccessKit.** With the AT-SPI bus enabled for the probe, `spike/a11y_probe.py` lists the app and dumps its accessibility tree.
- **Incremental build.** Append a line to `main.rs`, then rebuild, 2–3 times.

## Results

The configurations measured are the ones each toolkit's own idioms lead to:

- **GPUI:** the static chrome is cached entity views. Uncached numbers are noted.
- **iced:** hand-rolled virtualisation.
- **Rune:** rune-kit `Markdown` in `El::virtual_rows`, with chrome and rows wrapped in `memo`, and the markdown joined into one timeline selection group as session-view does it.

| Measure | Budget | GPUI 0.3.14 + gpui-component 0.11 | iced 0.14 | Rune @911058d + rune-kit |
|---|---|---|---|---|
| First frame, p95 of 20 warm runs | < 300 ms | **457 ms** (uncached 509) — **FAIL** | **177 ms** (next frame ≤ 221) — **PASS** | **193 ms** (next frame ≤ 242); 222 ms at load 8; **148 ms** with bundled fonts — **PASS** |
| PSS after 60 s idle, 10k items | < 100 MB | 106 MB (124–129 in other runs) — **FAIL** | **73 MB** — **PASS** | 110–125 MB with system fonts (anon 37–39, file 74–86); **98.6 MB** with the app's 4 fonts bundled and system fonts off — **PASS** (narrow; with bundled fonts) |
| Idle frames / CPU per minute | 0, < 10 ms | 0 frames, **630–721 ms/min** — **FAIL** | 0 frames, **0.03 ms/min** — **PASS** | 0 frames and 3.5–7.0 ms/min in 5 of 7 runs. One run 10.05 ms/min, and one drew 3 stray frames at 25.5 ms/min — **borderline** |
| Scrolling: frame CPU p99; frames over budget per 1000; fps | p99 < 6.9 ms, ≤ 1 dropped per 1000 | p50 3.9–4.3, **p99 6.3–7.3**; 4–18 over budget; 131–136 fps; dropped 0.8–4.6 per 1000 — **FAIL** (close) | p50 2.8–3.6, **p99 9.1–11.6**; 118–289 over budget; 144 fps; dropped 0.7–23 per 1000 — **FAIL** | p50 3.1–3.6, **p99 9.0–10.7** (13–14.5 at load ~4); 102–255 over budget; 141–144 fps; dropped not measured (see the notes) — **FAIL** |
| Same-load back-to-back scroll, 2 runs each | | p99 7.04 / 7.05 | p99 9.93 / 9.79 | p99 10.18 / 10.63 |
| Streaming 30 lines/s into the last item | < 1 ms per append, no full re-layout | **34–37 ms** per append; can't keep 30 fps; PSS grows to 195–222 MB — **FAIL** | **4.6–5.5 ms** per append; holds 30 fps — **FAIL** | **4.8–18.8 ms** per append (handler 0.015 ms); Rune's `update` phase is 11–13 ms per frame; hitches up to 0.55 s in one run — **FAIL** |
| Typing latency | < 16 ms | p50 5.6, p99 9.5 ms — **PASS** | p50 0.8, p99 1.4 ms — **PASS** | p50 6.3–7.0, p99 9.4–9.8 ms (input to encode) — **PASS** |
| Robustness: select and copy across code blocks | works | Works within a message; across messages not tested — **PASS** | Markdown cannot be selected — **FAIL** | Works **within and across messages**, through paragraphs, list items and code (verified with an X11 drag, Ctrl+C and xclip, and headless with `--script` + `--tree`) — **PASS** |
| Robustness: SIGSTOP/SIGCONT; compositor on/off | both work | both OK; compositor on: p99 8.5, idle 512 ms/min | both OK; compositor on: p99 9.6, idle 0.05 ms/min | both OK; compositor on: p99 11.6, idle 7 frames / 95 ms per min |
| Incremental build (touch main.rs) | < 15 s | dev 4.1–5.8 s, release 4.6–6.5 s — **PASS** | dev 1.6–2.1 s, release 6.3–8.0 s — **PASS** | dev **1.0–1.8 s**, release-quick 3.9–5.7 s — **PASS** |
| **Rows passed (of 8)** | | **3** | **5** | **5 + 1 borderline** (idle) |

Robustness is scored as one row: GPUI and Rune pass it, iced fails it on selection.

### Extra rows asked for (not in the plan's table)

| | GPUI | iced | Rune |
|---|---|---|---|
| AccessKit / AT-SPI | Present but shallow: 5 nodes (frame, 2 empty document frames, the composer entry) | **None**: not on the AT-SPI bus | **Full**: AT-SPI tree of 841 nodes (push buttons with names, labels, the text field). The tree is built only when a client activates it, so it costs nothing until then. The first full update took 3.2 ms (`RUNE_A11Y_LOG=1`). |
| Headless testing | Test-support crate only | None built in (`iced_tester` is a separate feature, not tried) | **Built in**, in debug builds and with the `tooling` feature: `--snap out.png` (1.4 s, same renderer), `--tree tree.json` (element and accessibility tree, 0.7 s), `--script` (taps, drags, keys, wheel on a fixed virtual clock), `--video` and `--trace`. The selection test above ran this way with no window. |
| Syntax highlighting in code blocks | Off (tree-sitter feature not enabled) | Off | On by default (built-in highlighter). Turning it off (`HK_DIAG_NO_SYNTAX`) did not change scroll cost. |
| Custom title bar | Client-side decorated, frameless | `decorations(false)` | **The native frame stays on X11**: `App::titlebar` only replaces it on macOS, Windows and GNOME/Wayland. |

## Notable problems

### Rune

- **Streaming is the weakest row, and noisy.**
  - The append handler takes 0.015 ms; the cost is Rune's `update` phase (commit and layout) at 11–13 ms per frame.
  - Re-parsing the growing message is not the cost: rune-kit `Markdown` keeps earlier blocks mounted. Each commit re-lays out the mounted window of rows, which by default is the viewport plus 2 viewports of overscan on each side.
  - With `virtual_overscan(0.5, 0.25)` it drops to 8.1 ms per append.
  - Across runs it ranged from 4.8 to 18.8 ms per append, with p99 frames up to 220 ms and one 0.55 s hitch. Before relying on streaming, report the hitch upstream with a `--trace`.
- **Scroll p99 is in iced's range.** p50 is about 3 ms, but p99 is 9–10.7 ms. Rune's split puts most of each frame in `update` (3.4–3.8 ms on average), with encode at 0.7–0.8 ms. Smaller overscan improves p99 to 8.2 ms. The wheel probe (`El::on_wheel` at the root) never fired for xdotool's button-4/5 events, so "dropped with input pending" is not available for Rune; frames over budget per 1000 are the comparable figure.
- **Memory depends on fonts.** Loading system fonts through fontconfig (Noto Sans and DejaVu Sans Mono, plus fallback for symbols) costs about 12–25 MB of PSS. Registering the 4 faces with `AppSpec::fonts` and calling `rune::text::set_system_fonts(false)` (`HK_BUNDLE_FONTS=1`) gives 98.6 MB and a 148 ms first frame. The catch is that glyphs missing from those fonts draw as boxes, so the app's icon glyphs would have to become SVG icons, which Rune supports (`icon(&Icon, size)`). See `spike/screenshots/rune-bundled-fonts.png`.
- **Idle is near zero but not quiet every time.** Most runs were 3.5–7 ms per minute. Two outliers:
  - one run drew 3 stray frames (25.5 ms per minute);
  - one `HK_DIAG_NO_SYNTAX=1` idle run drew 1 215 frames and used 6.2 s of CPU per minute.

  The cause of the outliers was not isolated, so this needs a look before relying on the idle row.
- **Pre-release dependency.** It is pinned to a `dev` git revision, and the app's workspace must repeat 8 patched crates at the same revision (Rune ships `check_rune_pins.py` for this). It needs Rust 1.99.1, and the maintainers take issues, not pull requests. A fat-LTO release needs a bigger build machine than this laptop.
- **What fitted well.**
  - The prototype compiled on the first try.
  - rune-kit `Markdown` streams by design, selects across blocks, highlights code and supports find.
  - `El::virtual_rows` measures real heights and handles stick-to-bottom.
  - `memo` and `on_frame_encoded` (per-frame `update_ms`/`encode_ms`) made the measuring straightforward.
  - AT-SPI works out of the box.

### GPUI / gpui-component

- **Idle is not idle on X11.** `gpui_linux` runs a 144 Hz calloop timer whenever the window is visible (`start_refresh_loop`), costing 0.5–0.7 s of CPU a minute. Fixing it means patching the vendored crate.
- **Startup is about 450 ms.** About 245 ms of it is in the first render, layout and paint, and gpui-component's `TextView` alone is about 115 ms.
- **Streaming collapses.** 34–37 ms per append, even with `TextViewState::push_str`, because `remeasure_items` re-lays out the whole item.
- **Scrolling is closest to passing.** p99 is about 7 ms with cached chrome, but each `TextView` costs about 2 ms per frame. Even under budget it reaches only 131–136 fps.
- **Churn and toolchain.** 793 crates, Rust 1.95, and gpui-component's 11th minor release since September. Caching the sidebar's view clips its badges, and the client-side-decorated window shows a transparent inset when the compositor is on.

### iced 0.14

- **No selectable text and no accessibility.** `text`, `rich_text` and `markdown` cannot be selected, and the app is absent from the AT-SPI bus.
- **No virtual list.** It is hand-rolled from `on_scroll`, spacers, `keyed_column` and `sensor`. Putting the spacers inside the `keyed_column` panics ("Downcast on stateless state").
- **Full re-layout on every update.** Each scroll message runs update, then view, then layout. The p99 spikes come from markdown parsing and shaping of newly visible items.
- **Quirks.** It picks the dGPU by default and honours `Xft.dpi` (both fixed with environment variables). An explicit markdown font overrode the code-block font, fixed with a custom `Viewer::code_block`.
- **Strengths.** It is truly event-driven: about 0 CPU when idle. It has the smallest memory (73 MB) and the fastest builds, and runs on stable Rust.

## Recommendation

Rule: a toolkit must pass every row to win outright. Otherwise, recommend the one closest to passing with the cheapest fixes, and estimate what those fixes cost.

**Rune.** It is tied with iced on rows passed (5), plus a borderline idle row. Its two failing rows are the same two iced fails, at similar magnitude. It passes the row iced fails outright (selection), and it brings AccessKit and the headless snapshot, tree and script tooling, which covers most of the plan's "screenshot diffs" and "xdotool end-to-end" test work. Estimated fix cost:

| Fix | Rune | iced |
|---|---|---|
| Streaming under 1 ms per append | Stream into a small tail row and freeze finished paragraphs into their own rows, so each commit lays out one paragraph. Coalesce appends to one per frame. Tune `virtual_overscan`. Chase the 0.55 s hitch upstream with a `--trace` attached. **1.5–2.5 d** | Same tail-item design. **1–1.5 d** |
| Scroll p99 under 6.9 ms | Tune overscan (measured gain: p99 down to 8.2 ms). Keep memo'd rows cheap. Use `on_frame_encoded` to find the remaining long `update` frames and file them upstream. **2–3 d, partly depends on upstream** | Off-thread markdown parse ahead of time, pre-measured heights, and a custom virtual-list widget with its own offset. **2–3 d** |
| Idle outliers | Find what drew the stray frames. **0.5 d** | — |
| PSS | Bundle the fonts and move the icon glyphs to SVG. **0.5 d** (measured: 98.6 MB) | — |
| Selection across markdown, code and messages | Done | A custom selectable-markdown widget on `iced::advanced`: hit-testing, drag, double- and triple-click, copy, across blocks and rows. **4–7 d** |
| Accessibility (not a plan row) | Done | None in iced 0.14 |
| **Total** | **≈ 4–7 dev-days**, with upstream risk on scroll and streaming | **≈ 7–13 dev-days**, all in our own code |

**Gate before committing.**

1. Pin Rune at `911058d` and vendor it (`cargo vendor` works with git sources).
2. Spend the first 2 days on the streaming tail-row and overscan fixes in `spike/rune-proto`.
3. Rerun `spike/bench.py … all` under the same load. If Rune does not reach scroll p99 ≤ 6.9 ms and streaming ≤ 1 ms per append, or upstream issues stall, **fall back to iced**: same fixes, plus the selection widget.

Keep both prototypes buildable for that comparison. Not recommended: GPUI. It would need a fork of `gpui-pre-linux` for idle, and its streaming is 7× worse than either alternative.

## Reproduce

```bash
S=/path/to/target-root   # e.g. the session scratchpad spike-target
(cd spike/iced-proto && CARGO_TARGET_DIR=$S/iced cargo build --release)
(cd spike/gpui-proto && CARGO_TARGET_DIR=$S/gpui cargo build --release)          # rust-toolchain.toml → 1.95.0
(cd spike/rune-proto && CARGO_TARGET_DIR=$S/rune cargo build --profile release-quick)  # → 1.99.1
python3 spike/bench.py $S/iced/release/iced-proto all --out iced.jsonl
python3 spike/bench.py $S/gpui/release/gpui-proto all --out gpui.jsonl
python3 spike/bench.py $S/rune/release-quick/rune-proto all --out rune.jsonl
# Rune headless: rune-proto --snap a.png --size 1887x1068 | --tree t.json --settle | --script s.json --tree t.json --at 1.0
# AT-SPI: enable the a11y bus for the probe, run spike/a11y_probe.py <name>, then restore IsEnabled=false
# diagnostics: HK_LOG=1 / RUNE_GPU_LOG=1 (adapter), HK_ANY_GPU=1 (no pinning), HK_TRACE=1 (GPUI startup phases)
# GPUI: HK_DIAG_NO_TEXTVIEW, HK_DIAG_NO_INPUT, HK_DIAG_NO_CACHE, HK_DIAG_FULL_REPARSE
# Rune: HK_BUNDLE_FONTS, HK_DIAG_OVERSCAN=<viewports>, HK_DIAG_NO_SYNTAX, HK_DIAG_NO_MEMO
```

Screenshots in `spike/screenshots/`:

- `*-default.png`: each toolkit's layout.
- `gpui-selection.png`: GPUI's cross-block selection.
- `iced-selection.png`: shows that nothing gets selected.
- `rune-selection.png`: Rune, real X11 drag.
- `rune-selection-headless.png`: Rune, headless `--script` drag across two messages.
- `rune-headless-snap.png`: Rune `--snap` at 2×.
- `rune-bundled-fonts.png`: bundled-font mode; icon glyphs draw as boxes.
- `*-compositor-on.png`: each toolkit with compositing on.
