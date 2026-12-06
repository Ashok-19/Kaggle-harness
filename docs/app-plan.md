# Desktop app plan: operate the harness without a CLI

> **Toolkit decided (2026-11-29): iced 0.14.** The spike is in [research/10-ui-spike.md](research/10-ui-spike.md). Iced passed 5 of the 8 budgets, GPUI 3, and Rune 5 plus a borderline idle result. The user picked iced. Before the app screens are built, three of its gaps get closed as reusable widgets in `crates/hk-ui`:
> - selectable markdown and code text that works across messages;
> - a virtual transcript list that parses markdown and shapes text off-thread, with overscan;
> - streaming into a small tail item, freezing each finished paragraph.
>
> Each is re-measured with the spike bench against the same budgets.
>
> **Result (2026-11-29).** `crates/hk-ui` passes 7 of 8 rows. Scroll p99 is 5.6–6.1 ms with 0 dropped frames, and selection works across messages. Streaming costs 2.4 ms per update because iced redraws the whole window. The user chose to batch streamed text to about 10 screen updates a second (`StreamBatcher`), which costs about 1 ms. Everything else keeps full 144 Hz.

This plan comes from an Opus review with web research (2026-11-28). The user decided the toolkit question: a 2-day spike of GPUI vs iced, and the winner is picked by measurement. The look follows [app-design.md](app-design.md). The backend is the `hk serve` control socket ([serve-kickoff.md](serve-kickoff.md)).

## The target machine

- **GPU.** AMD Renoir iGPU (radeonsi) plus an RTX 3050 (PRIME on-demand). The app always runs on the iGPU. The NVIDIA card stays asleep and its VRAM stays free for workers.
- **Display.** 1920×1080 at **144 Hz**, so a frame has 6.9 ms.
- **Desktop.** XFCE on X11.

## Toolkit spike (2 days)

The same layout, built twice: a sidebar, a 10k-item transcript fixture with markdown and code blocks, a composer and a ledger table. Both use the app-design.md tokens. One build uses GPUI with gpui-component (pinned and vendored); the other uses iced 0.14.

| Measure | Pass |
|---|---|
| First frame, p95 of 20 warm runs | < 300 ms |
| PSS after 60 s idle with 10k items | < 100 MB |
| Idle | 0 frames, < 10 ms CPU per minute |
| Scrolling | p99 frame < 6.9 ms, ≤ 1 dropped frame per 1000 |
| Streaming 30 lines/s into the last item | < 1 ms CPU per append, no full re-layout |
| Typing latency | < 16 ms |
| Robustness | text selection and copy across code blocks; suspend/resume; compositor on and off |
| Incremental build | < 15 s |

GPUI wins only if it passes every row. Otherwise it's iced.

## v1 scope: no CLI needed

| Area | In v1 |
|---|---|
| Service | A pill in the account row: Start, **Start paused** (`hk serve --hold`: socket and reads only, nothing dispatched), Stop, Drain+stop. Install and upgrade live in the setup wizard. |
| Setup wizard | A row of checks (Claude login, Kaggle auth, gh, bwrap, Python 3.13 for exact-objective), each with a Recheck button. Also: Kaggle `kaggle.json` import, the Slack step (copy manifest, masked token fields, test and ping), and the limits test. |
| Kickoff | A URL plus goals composer. Onboarding progress, with evidence for each item. A not-entered card with an Open rules button (the app never accepts terms). Interview round cards (radio groups, the recommended option preselected, Enter accepts all, G means go, optional notes). An approval form with a badge on each field, a tick required for each must-confirm field, and editable plan, directions and seed ideas. |
| Competition view | Live transcript, task-stage card, activity line with a timer, experiment cards, and a worker pane with stop and expand. An Actions menu: step, rerun, strategist, audit, reconcile, split, submit, LB, frontier. |
| Results | A virtual ledger table, the CV vs LB chart and experiment detail (diff against the parent, commit sha). |
| Ideas and directions | An ideas and tombstones board (add, edit, withdraw) and a directions editor that shows each direction's class and how it is enforced. |
| Plan and gates | Plan with its pending diffs (Veto or Apply, with a countdown). A gates inbox across all competitions with approve, reject and a 60 s undo. Final picks shown side by side. |
| Kaggle | Jobs and quota. The Quantum per-task bank and champions, with assemble, probe, ingest, drift-check and reverify. |
| Compute and usage | The limits profile editor, a week-grid editor for time windows, a temporary override, live per-worker meters, pacing settings with 5 h and 7 d meters, and the tokens report. |
| Other panes | Git (link, push, status), facts, audits, the digest (with Send to Slack), a searchable event log, an "Inspect prompt" drawer, and the sources allowlist. |
| Settings | Theme, fonts, density, keymap and notifications. |

**Not in v1:** split view (a convenience, not control), hackathon onboarding (its backend is M2) and phone push (Slack covers it).

## Architecture

**Client.** A thin client. A shared `hk-proto` crate holds the types. One tokio thread owns the socket; the UI gets reducer-built view models over a channel. The app never reads workspace files, so there is one parser and one permission model.

**Socket methods.** Calls that change things carry `expect_rev`. Long-running calls return `{op_id}`, report through `op.progress`, and can be stopped with `op.cancel`.
- **Handshake and health:** `hello` (version and capabilities), `status`, `doctor.run`.
- **Competitions:** `comp.list|get|pause|resume|settings.set|allow`.
- **Kickoff:** `kickoff.start|get|answer|edit|approve|cancel`.
- **Gates:** `gate.list|approve|reject|undo`.
- **Plan:** `plan.get|veto|apply`.
- **Ideas and directions:** `idea.add|edit|withdraw`, `ideas.list`, `tombstones.list`, `directions.list|add|edit|retire`.
- **Results:** `ledger.query|series`, `exp.get|diff`, `facts.list`, `audits.list`, `digest.get|send`.
- **Kaggle:** `jobs.list`, `quota.get`, `objective.*`.
- **Git:** `git.status|link|push`.
- **Limits:** `limits.get|set|window.upsert|window.rm|override|test`.
- **Usage:** `usage.get|set`, `tokens.report`.
- **Slack and secrets:** `slack.test|manifest`, `secrets.set|status`.
- **Transcripts and events:** `runs.list`, `transcript.read` (with the run's usage stats), `transcript.line` (a tool call's full input or result), `events.query`, `events.subscribe{topics, since_seq}`.

**Events.** Each event is `{seq, ts, topic, kind, data}`. The service sends `resync_required` when a client's queue overflows. Transcript items are pushed from a server-side tail of `transcript.jsonl` (worker text, a collapsed tool summary, result), and byte offsets serve as resume cursors.

**Service states.** Not installed, stopped, starting, running, draining, failed (showing the last journal lines and a Restart button), and version mismatch (read-only, with an Upgrade button). Starting is `systemctl --user start hk.service`, then wait for `hello`. There is never an autostart.

**Secrets.** Typed into password fields; paste works and there is no reveal. They are sent only over the 0600 socket with a peer check and stored by the service. The app shows only a fingerprint or the last 4 characters.

**Desktop integration.**
- Single instance via `$XDG_RUNTIME_DIR/hk/app.sock`.
- Settings in `~/.config/hk/app.toml` and `themes/*.toml`. Layout in `~/.local/state/hk/layout.json`.
- Packaged as one `.deb` with `hk` and `hk-app` at the same version, a desktop entry and icons. No autostart and no tray icon.

## UX notes

- **Layout and shortcuts.** As in app-design.md. Nav: Overview, Inbox, Ideas, Compute, Settings. `Ctrl+K` opens the palette, `Ctrl+1..9` switches competitions, `Ctrl+I` opens the inbox (J/K, A/R, Ctrl+Z), `Ctrl+L` the ledger, `Ctrl+.` pauses.
- **Confirmations.** Reducing spend or autonomy takes one click. Increasing it asks for confirmation.
- **Notifications.** The service sends them (desktop and Slack), so they arrive even when the app is closed. The app reports when it has focus, and the service then skips the desktop notification.
- **Overview.** A phase timeline bar, champion holdout and LB, gap to the top 3, a best-so-far sparkline, experiments per 24 h, idle hours, and a "since you last looked" strip.
- **Competition chart.** A best-so-far CV step line, a scatter of every experiment, LB dots, shaded paused spans and plan-change markers.
- **Zero CPU when idle.** Only the timer region redraws. Animations stop when the window loses focus.

## Milestones

1. Spike.
2. `hk-proto` and the backend socket methods, a mock server that replays recorded Titanic events, and the client.
3. Shell (theme, sidebar, palette, keymap, service pill).
4. Setup wizard.
5. Kickoff.
6. Transcript and the live cards.
7. Gates, plan, ideas, directions.
8. Ledger, chart, jobs.
9. Limits, usage, tokens.
10. Objective, git, facts, audits, digest, logs.
11. Packaging and the performance gate.

Only after that is the first real competition kickoff run.

## Tests

- Reducer and view-model unit tests.
- Toolkit action tests.
- Screenshot diffs on Xvfb with lavapipe.
- xdotool end-to-end tests against the mock server.
- A `hk-app --bench {startup,scroll,idle,stream}` gate, run on this laptop.

## Not to build

Terminal, editor, browser, plugins, theme marketplace, an app-side database, auto-update, autostart, a tray icon, Wayland/Windows/macOS work, LLM calls from the app, and custom markdown or chart engines beyond line and scatter.
