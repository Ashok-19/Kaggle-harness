# 07 - Rust desktop UI stack for Kaggle-harness (as of 2026-11-28)

Legend: **[verified]** = I read the primary source page. **[unverified]** = search snippet, secondary source, self-reported, or my own judgment. "Judgment" means my inference, not a sourced fact.

## 0. Bottom line

- **Recommendation: Tauri 2 shell + light JS frontend (Svelte or Solid, no heavy UI kit), over a headless Rust core daemon.** The UI is a thin, replaceable client.
- **Fallback / "full Rust" path: GPUI via the `gpui-kit` / `gpui-component` crates**, built later against the same core protocol. It is the only pure-Rust option with Markdown, tables, charts, virtual lists and a tree-sitter code editor already in one component library.
- **Core design matters more than the UI toolkit.** The drift problem is solved in the core (goal pinning, context control). So make the UI cheap to build and cheap to throw away.
- **Biggest honest caveat:** no source I found gives trustworthy idle or busy RAM for any of these frameworks with a 10k-line transcript. All RAM figures below are **[unverified]** ranges. The plan must include a one-day spike that measures PSS on the user's machine.

## 1. Comparison table

RAM and size figures are my judgment unless cited. "Transcript fit" is the critical axis: streaming Markdown, code highlighting, selectable and copyable text across blocks, virtualized scroll.

| Framework | Idle / busy RAM (10k-line transcript) | Transcript fit | Charts / tables | Linux quality | Maturity / churn | AI-agent dev speed | Real agent apps |
|---|---|---|---|---|---|---|---|
| **Tauri 2 + JS** | ~100-300 MB incl. WebKitGTK helper processes **[unverified]** | Best: browser text selection, marked/markdown-it, shiki/highlight.js, TanStack-virtual, CodeMirror merge view | Best: uPlot/ECharts, AG Grid/TanStack Table | WebKitGTK only; DMABUF/NVIDIA/Wayland workarounds | Stable 2.x; huge web ecosystem | Best (models know React/Svelte/TS deeply) **[unverified, judgment]** | opcode (22.5k stars) |
| **GPUI + gpui-component** | ~100-250 MB, GPU atlas + Vulkan **[unverified]** | Good on paper: native Markdown + HTML, virtual list, tree-sitter editor | Table (virtual, sortable) and "Chart" listed | Wayland + X11 but needs Vulkan | gpui crate 0.2.2 is old; kit is 0.x; high churn | Weak: sparse training data, git-pinned APIs **[unverified, judgment]** | Zed agent panel; Longbridge Pro |
| **iced 0.14** | ~60-150 MB **[unverified]** | Markdown widget (incremental parse), text_editor; code highlight and cross-block selection are weak | `table` widget added 0.14; charts via plotters/canvas | wgpu or tiny-skia; COSMIC proves Wayland | Pre-1.0, breaking each release | Medium; Elm-style is learnable | COSMIC desktop apps |
| **egui/eframe** | ~100 MB reported for one app **[unverified]** | Poor-medium: egui_commonmark + syntect; labels selectable but not across blocks; large scroll areas CPU-heavy | egui_plot, egui_extras tables | X11-centric docs; Wayland via winit; AccessKit off Linux | "New releases will have breaking changes" | Good (lots of examples) | Rerun Viewer (not an agent app) |
| **Slint 1.x** | ~30 MB reported (software renderer) **[unverified]** | Styled text + Markdown since 1.16; no code highlighting, no virtualized rich transcript | No charts; basic tables | Backends femtovg / Skia / software; AccessKit since 1.1 | Stable 1.x API; royalty-free license for proprietary desktop | Medium: DSL `.slint` less known | Mostly embedded/industrial |
| **Dioxus native (Blitz)** | Unknown | Risky: HTML/CSS engine in beta, text selection undocumented | Reuse web chart libs? Not without JS: no | wgpu; AccessKit | "Experimental"; Blitz 0.3 beta | Good for Dioxus syntax, poor for gaps | None found |
| **Freya** | Unknown | Has rich-text selection and `VirtualScrollView` | Few | Skia | 0.5 stable, 0.6 alpha | Low | None found |
| **Makepad** | Unknown | Own DSL; code editor exists; Markdown/table not confirmed | Few | OpenGL | No releases listed; "work" branch moves weekly | Very low | None found |
| **Xilem** | Unknown | Parley text stack; no widget list | Few | wgpu + AccessKit | Self-described "experimental" | Very low | None found |

## 2. Evidence by framework

### Tauri 2 (+ web frontend)
- On Linux, Tauri renders through WebKitGTK; the official docs describe DMABUF / Wayland "Error 71" crashes that need `WEBKIT_DISABLE_DMABUF_RENDERER=1` (slower path) or `__NV_DISABLE_EXPLICIT_SYNC=1` on NVIDIA. **[verified]** https://v2.tauri.app/develop/debug/linux-graphics/
  - Meaning: the user's Ubuntu 6.8 box is a supported target, but expect one GPU-driver workaround and a documented env-var fallback. Ship it in the launcher.
- No alternative Linux webview has shipped; CEF is what the Tauri team appears to pursue and Servo is far behind. **[unverified, community posts]** https://blog-ximei-me.pages.dev/blog/en/2025/1008-tauri-issue and https://github-redirect.dependabot.com/tauri-apps/wry/discussions/1014
- Memory: Tauri's own benchmark (cited in an issue) claims Electron ~2x Tauri on Linux, while independent idle tests show 10-25% gaps and warn Tauri's footprint "may increase very rapidly" in real use. **[unverified]** https://github.com/tauri-apps/tauri/issues/5889 and https://dev.to/gethopp/tauri-vs-electron-performance-bundle-size-and-the-real-trade-offs-1el4
  - Meaning: do not promise "light on RAM" for Tauri. Its win over Electron is binary size and Rust core, not necessarily RSS. Measure PSS (helper processes are shared).
- opcode: a GUI for Claude Code; stack is Tauri 2 (Rust), React 18, TypeScript, Vite, Tailwind, SQLite via rusqlite; runs the `claude` CLI as a child process, browses `~/.claude/projects/`, manages checkpoints/forks; Linux builds as .deb/.AppImage; AGPL-3.0. **[verified]** https://github.com/winfunc/opcode
  - Meaning: direct precedent for "Tauri + Rust core driving the Claude CLI". AGPL: study, do not copy code.
- Rust-WASM frontends (Leptos/Dioxus-web/Yew): I did not research them in depth. Judgment: they keep Rust-only source but add a WASM build step, a smaller ecosystem for virtualized lists/charts/Markdown, and weaker AI-model familiarity than TS. They still run inside WebKitGTK, so they carry every Tauri drawback and add friction. Not recommended.

### GPUI (Zed)
- The `gpui` crate is on crates.io: latest 0.2.2 published 2025-10-22, ~593k downloads, repo is zed-industries/zed. **[verified]** https://crates.io/api/v1/crates/gpui
  - Meaning: it is "usable outside Zed", but the official crate lags. Real apps use pinned git snapshots.
- `gpui-component` (Longbridge): native Markdown and HTML rendering, virtual list, virtualized Table (sortable, resizable), built-in charts, tree-sitter code editor "stable at 200K lines"; Linux listed among platforms; install snippet pulls `gpui-kit`. **[verified, self-reported by README]** https://raw.githubusercontent.com/longbridge/gpui-component/main/README.md
- `gpui-kit`: one crate re-exporting GPUI snapshot + base + component + assets; 75+ components; AccessKit; version numbers in the README are inconsistent (0.7 vs 0.12); used in Longbridge Pro, a commercial desktop app. **[verified, self-reported]** https://raw.githubusercontent.com/longbridge/gpui-kit/main/README.md
- Linux: Zed requires Vulkan; documented problems with some AMD drivers (amdvlk) and GPU selection; works on both Wayland and X11. **[verified]** https://zed.dev/docs/linux
  - Meaning: fine on a normal Ubuntu desktop; a risk on odd GPU/VM setups.
- Zed agent panel: external agents integrate via ACP; panel shows per-file diffs and multi-buffer review. **[verified]** https://zed.dev/docs/ai/agent-panel. The docs page does not state it is built on GPUI, but Zed is a GPUI app (general knowledge, **[unverified]** here).
- RAM: Zed's own page claims ~600 MB; third-party idle numbers range 50-420 MB with unclear methods. **[unverified]** https://zed.dev/compare/vscode
  - Meaning: GPUI is not automatically "low RAM". An editor with LSPs is not comparable to a chat shell.
- Unverified by me: whether gpui-component's Markdown view supports drag-selecting text across several blocks, and how it streams partial Markdown. This is the single most important thing to spike before choosing GPUI.

### iced
- 0.14.0 (released 2025-12-07): new `table`, `grid`, `sensor` widgets; Markdown widget gets incremental parsing, custom rendering, images, tasklists; reactive rendering; IME; cosmic-text 0.15; wgpu 27; many `Widget` trait changes. No benchmark figures, and a11y is not discussed. **[verified]** https://github.com/iced-rs/iced/releases/tag/0.14.0
- COSMIC desktop uses iced. **[unverified, news coverage]** https://www.linux.org/threads/phoronix-iced-0-14-released-for-popular-rust-cross-platform-gui-library.59755/latest
  - Meaning: best-supported pure-Rust option on Linux Wayland, and it has a streaming-friendly Markdown widget. Missing: syntax-highlighted code blocks inside Markdown out of the box, and cross-block selection. Each release breaks the Widget API, which hurts AI-written code.

### egui / eframe
- Self-described: "interfaces are still changing", "New releases will have breaking changes"; not suited for projects needing stability; very large scroll areas and complex UIs can be CPU-heavy; AccessKit covers Windows and macOS only; docs list X11/xcb setup only. **[verified]** https://github.com/emilk/egui
- `egui_commonmark` supports tables, tasklists, and syntect highlighting (feature `better_syntax_highlighting`); 26 releases, 15 breaking. **[unverified, docs.rs/lib.rs snippets]** https://docs.rs/crate/egui_commonmark/0.23.0/source/README.md
  - Meaning: fastest path to a prototype, worst long-run fit for a long streaming transcript (immediate mode re-lays out text each frame, no reliable cross-block selection).
- One developer reported egui app ~135 MB vs Slint ~30 MB. **[unverified, anecdote]** https://dev.to/trystan_sarrade/how-i-took-my-rust-gui-from-135-mb-to-30-mb-by-ditching-the-gpu-2i7d

### Slint
- Stable 1.x API; licenses: royalty-free (proprietary desktop), GPLv3, commercial; backends femtovg, Skia, software; bindings Rust/C++/JS/Python. **[verified]** https://github.com/slint-ui/slint
- 1.16 (2026-04-16) added styled text with Markdown; 1.17 (2026-06-24) added drag and drop, tray icons, tooltips; AccessKit since 1.1. **[unverified, snippets]** https://slint.dev/blog/slint-1.16-released and https://slint.dev/blog/slint-1.17-released
  - Meaning: lowest RAM and most stable API of the native options. No chart library, no code highlighter, no virtualized rich transcript. The `.slint` DSL is less known to models. Royalty-free license acceptable only if terms (attribution) are fine: check before use.

### Dioxus native / Blitz, Freya, Makepad, Xilem
- Dioxus 0.7 introduced Dioxus Native; the Blitz README still says beta with "many bugs and missing features"; a text-selection and scroll story is not documented. **[verified]** https://github.com/DioxusLabs/blitz and https://github.com/DioxusLabs/dioxus/releases
- Freya: 0.5 stable, 0.6 alpha, rich-text selection and `VirtualScrollView` listed, Skia renderer. **[verified]** https://github.com/marc2332/freya
- Makepad: README states no release version; `work` branch is "fast-moving". **[verified]** https://github.com/makepad/makepad
- Xilem: README says "experimental". **[verified]** https://github.com/linebender/xilem
  - Meaning: all four are rejected for a one-person project on a competition clock. Revisit in 2027.

## 3. Scoring (1-5, judgment) for this app's needs

| Need | Tauri+JS | GPUI | iced | egui | Slint | Others |
|---|---|---|---|---|---|---|
| Streaming Markdown + code highlight + selectable text | 5 | 3-4 (spike) | 3 | 2 | 2 | 1-2 |
| Table + charts + diff/file viewer | 5 | 3-4 | 2 | 3 | 2 | 1 |
| Idle/busy RAM | 3 | 3 | 4 | 3-4 | 5 | ? |
| Linux quality | 3 | 4 | 4 | 3 | 4 | 2-3 |
| API stability | 5 | 2 | 2 | 2 | 5 | 1 |
| AI-agent dev speed | 5 | 2 | 3 | 4 | 3 | 1-2 |
| "Full Rust" | 2 | 5 | 5 | 5 | 5 | 5 |

## 4. Recommendation and trade-off

**Primary: Tauri 2 + Svelte (or Solid) + a few small libraries**: marked or markdown-it with shiki (streaming-safe incremental render), TanStack Virtual for the transcript, uPlot for CV/leaderboard charts, TanStack Table for the experiment ledger, CodeMirror 6 (merge view) or Monaco-free diff viewer, Tauri's notification plugin. Keep dependencies few; no Electron-style bundling of Node at runtime.

**Fallback: GPUI + gpui-kit**, started only if the PSS measurement or WebKitGTK stability fails the user's bar, or if "full Rust" becomes a hard requirement. Spike first: stream 10k lines of Markdown, drag-select across blocks, copy, scroll; measure RSS.

**Trade-off (one paragraph):** The user wants Rust, low RAM and no bloat, but the product is a text-heavy control center whose dominant risk is not UI cost but agent drift, and whose dominant UI feature is a long, selectable, highlighted, streaming transcript. The browser engine is the only stack that solves that feature completely today, has a ready charts/table/diff ecosystem, and is the stack AI coding agents write fastest and most correctly, at the price of WebKitGTK quirks, a JS toolchain, and a RAM bill that is probably not much better than a lean Electron app. Pure-Rust options give a single-language, memory-safe, smaller-footprint binary but force the one developer (and the agents) to build or debug missing text, selection and chart pieces on churning APIs, which burns the scarce resource: time before the competition deadline. Because the core is a headless daemon behind a versioned protocol, choosing Tauri now does not lock the user in; a GPUI or iced client can be added later without touching the harness logic.

## 5. UI-to-core communication

Design: `harnessd` (headless Rust daemon/lib) owns sessions, competitions, the Kaggle CLI driver, the ledger and the Claude engine process. Clients (desktop UI, CLI, later web or phone) attach to it.

1. **In-process (Tauri commands)**: simplest, but couples the core to the UI process lifecycle. Closing the app would kill 2-3 autonomous multi-hour runs. Reject as the only path.
2. **Local socket + JSON-RPC (recommended)**: the daemon listens on a Unix domain socket (`$XDG_RUNTIME_DIR/kaggle-harness.sock`, file mode 0600) and stdio; the UI connects and reconnects at will. Runs continue when the UI closes. The same socket serves a CLI (`harness status`) and tests.
3. **Codex-style app-server protocol (adopt the shape)**: Codex app-server is JSON-RPC 2.0 (with the `jsonrpc` field omitted) over stdio JSONL by default, also WebSocket and Unix socket; requires `initialize`/`initialized`; models work as Thread -> Turn -> Item; supports `turn/steer` and `turn/interrupt`; generates version-matched TypeScript and JSON Schema via `codex app-server generate-ts` and `generate-json-schema`; it drives the VS Code extension. **[verified]** https://learn.chatgpt.com/docs/app-server
   - Meaning: copy its primitives and lifecycle, not its code. Map ours to: Competition -> Session (a thread) -> Turn -> Item (message, tool call, kernel job, experiment row, diff). Add server-push notifications for job state and leaderboard changes. Generate TS types from Rust structs (schemars or ts-rs) so the frontend and the agents building it share one typed contract.

**Engine side (core -> Claude):** drive the `claude` CLI in headless mode. `claude -p` supports `--output-format stream-json` (newline-delimited events), `--include-partial-messages` for token deltas, `--resume <session_id>`, and `--permission-mode` / `--allowedTools`; the `system/init` event reports tools, MCP servers and a `capabilities` array for feature detection; `parent_tool_use_id` links subagent messages. **[verified]** https://code.claude.com/docs/en/headless
- **Important:** `--bare` (the recommended scripted mode, planned to become default for `-p`) "doesn't use your subscription login" and never reads OAuth credentials or the keychain. It needs `ANTHROPIC_API_KEY`. **[verified]** same page. Because the user may only use their subscription, do not use `--bare`; instead control context with explicit `--append-system-prompt`, `--settings`, `--mcp-config` flags and an isolated working directory. Whether Agent-SDK/`-p` use on a subscription is permitted for this purpose is a terms question I did not verify; check Anthropic's current usage policy before building autonomous runs.
- Alternative engine interface: Agent Client Protocol (JSON-RPC over stdio, reuses MCP JSON types, adds diff types). **[verified]** https://agentclientprotocol.com/overview/introduction. Zed's adapter wraps the Claude Code SDK for ACP; it is an npm package (`@zed-industries/claude-code-acp`) **[unverified]** https://zed.dev/blog/claude-code-via-acp. A community Rust port exists **[unverified]** https://docs.rs/crate/claude-code-acp-rs/0.1.0. Meaning: ACP is a good interop option but adds a Node dependency; plain `claude -p` stream-json is leaner and what opcode effectively does.

## 6. Linux specifics for the user's box (Ubuntu, kernel 6.8)

- Ship a launcher that sets Tauri's documented fallbacks on failure (DMABUF env var) and logs the WebKitGTK version. Ubuntu packages `webkit2gtk-4.1`; older instructions for 4.0 appear in opcode's README troubleshooting. **[verified]** https://github.com/winfunc/opcode and https://v2.tauri.app/blog/tauri-2-0-0-alpha-3/ (snippet)
- AppImage + Wayland: the default linuxdeploy GTK plugin can force X11 and break Wayland; prefer .deb for a single-user local install. **[unverified]** https://dev.to/fengzeng/fixing-wayland-crashes-in-tauri-appimage-linuxdeploy-gtk-issue-1381
- The 4 GB local GPU is irrelevant to Tauri (CPU/compositing path); GPUI/iced/wgpu apps would use it via Vulkan, which can compete with local tests. Another reason to prefer a webview.

## 7. Proposed next steps (cheap, ordered)

1. Define the protocol first (threads/turns/items, job and ledger notifications) and generate TS types from Rust.
2. Build `harnessd` with a mock engine; build a minimal Tauri + Svelte client against it.
3. Spike A (half day): the Tauri client renders a synthetic 10k-line streaming transcript; record PSS via `smem`/`/proc/*/smaps_rollup`, scroll smoothness, selection/copy.
4. Spike B (half day, only if A disappoints): same transcript in a `gpui-kit` window; also test cross-block text selection and partial-Markdown streaming.
5. Decide with numbers, not articles.

## 8. What I could not verify

- Any measured idle/busy RAM or binary size for any listed framework on a 10k-line transcript. All numbers are anecdotes or judgment.
- Whether `gpui-component` Markdown supports cross-block selection and streaming appends.
- Whether the Zed agent panel is documented as GPUI-built (it is, to my knowledge, but the docs page I read does not say it).
- Rust-WASM frontends (Leptos/Dioxus-web/Yew): not researched in depth.
- Coding-model familiarity per framework: judgment only, no benchmark found.
- Subscription terms for programmatic `claude -p` use.
