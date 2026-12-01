The harness can now run a role on its own engine. The harness defines and runs every tool, and controls how long sessions clear their context. Claude Code's built-in tools are not used. Code mode lets the model script its read-only tool calls. It's off by default and switched on per role. This release also fixes a security gap and a gap in usage accounting. Upgrade if you run 0.1.25 or earlier, and restart the app.

## New

- **Own engine, per role.** `hk engine <role> own` switches a role over; `hk engine <role> claude` switches it back.
  - **The harness runs the tools.** It defines and runs every tool the model sees: Bash, Read, Write, Edit, Glob, Grep, WebFetch and the harness's own tools. They run in the worker's sandbox and cgroup, and every guard runs in the harness's own code.
  - **`claude` has no tools of its own.** It's the unmodified binary, logged in as you. It keeps the conversation and sends the requests, so prompt caching works as usual. Its only connection is a small bridge that hands each tool call to the harness.
  - **Long sessions:** old tool results are cleared on Anthropic's side, but only when a clear frees at least half the context limit. Otherwise the session restarts from its checkpoint at the limit, as before. The model's own messages and tool calls are never cleared.
  - **The sandbox hides your login.** The tool sandbox hides `~/.claude` and has no harness socket. `claude`'s own sandbox runs in a limited scope.
- **Code mode** (`hk engine <role> code-on`, own engine only):
  - The model can run a short Python script that calls its read-only tools and prints only what it needs.
  - Scripts have no network and no files. They're capped at 30 tool calls and 120 s, and every call goes through the same guards as a direct one.
  - Proposing, recording and submitting stay direct calls.
- **Clearing switch:** `hk engine <role> clear-off` turns server-side clearing off for a role.
- **A/B accounting:** each run's token record says which engine ran it.

## Benchmarks (Haiku 5.5 low unless noted; same tasks and tools on both engines)

- **Tabular task with known answers** (fix a buggy baseline, avoid a leaky column, hidden holdout AUC; best possible 0.861):
  - Haiku, 3 runs each: claude engine 0.849, own engine 0.848, own engine with code mode 0.847. Every run dropped the leak and settled on the same model. The own engine used about 35% fewer tokens.
  - Sonnet 5.5 medium, 3 runs each: claude engine 0.839, own engine 0.841, with 58% fewer tokens on the own engine.
- **800-run audit task** (5–12M tokens a run; restarts from the files at the context limit):
  - Every completed run, on every engine, scored 9/9 on the report and got the 800 summaries right (one run had 799).
  - Cost-weighted usage per completed run, 800 files: claude engine 2.3M, own engine without clearing 2.2M, own engine with code mode 0.9–1.4M. The earlier clearing setting cost 3.1M.
  - With clearing now needing to free half the context, a balanced 400-file round came out even: claude engine 0.9–1.1M, own engine 1.1–1.2M, with the same quality.
  - Haiku at low effort sometimes gave up on the 800 hand-written files, on both engines.

## Fixed

- **Security:** a worker's Bash could reach the harness socket and call `hook_reset`, wiping its own loop detection and web budget. `hook_reset` now only forgets file reads and repeat pointers, which only costs the worker its own tokens.
- **Usage accounting:** a claude-engine run stopped at the context limit (or by a timeout or overage) recorded no tokens. It now records the usage of every message it sent.
- **After a compaction or clear,** repeated harness lookups (`goal_show`, `ledger_query` and others) return their content again, not a pointer to a result that's gone.
- **Less background traffic:** workers start with Claude Code's non-essential traffic off (telemetry and feature flags). Usage reporting is unaffected.

## Safety nets

- **Overage is checked before results go back.** On the own engine, a tool result is held until the model's reply has finished and any usage event has been read. A reply that ran on extra usage stops every dispatch before `claude` can send another request.
- **Every tool call checks the usage governor first.** A call never runs after the usage policy says to pause.
- **Login problems pause dispatch.** If `claude` reports a login problem, all dispatch pauses for 30 minutes rather than retrying.
- **A failed init check falls back.** A run whose start-up check fails moves its role back to the claude engine.
