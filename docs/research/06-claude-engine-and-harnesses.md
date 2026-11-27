# 06 - Claude engine on a subscription, and harness designs to learn from

Date of research: 2026-11-28. Tags: **[verified]** = I read the primary source page this session; **[unverified]** = search snippet, secondary press, or not read.

---

## Part A - Driving Claude on a subscription

### A1. Is a personal self-built harness allowed to use a Pro/Max login?

**Short answer: yes, if it is *your own login*, drives the *unmodified `claude` binary* (directly, or via the Agent SDK which bundles it), and stays within "ordinary, individual usage". What is not allowed is extracting the OAuth token and calling the API yourself (what OpenCode did), or serving other people on your plan.**

Primary text, Claude Code "Legal and compliance" page (https://code.claude.com/docs/en/legal-and-compliance) **[verified]**:

- "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude Code and the Agent SDK."
- "OAuth authentication is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra, Team, and Enterprise subscription plans and is designed to support ordinary use of Claude Code and other native Anthropic applications."
- "Developers building products or services that interact with Claude's capabilities, including those using the Agent SDK, should use API key authentication... Anthropic does not permit third-party developers to offer Claude.ai login into their own applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials or session tokens - sign-in to a Claude account must complete through Anthropic's own flow."
- "Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their own Claude subscription..."
- "The Claude Code binary must not be modified... customers may not remove, disable, or restrict any authentication method built into it."
- "Anthropic reserves the right to take measures to enforce these restrictions and may do so without prior notice."

Agent SDK overview (https://code.claude.com/docs/en/agent-sdk/overview) **[verified]**: "Unless previously approved, Anthropic does not allow third party developers to offer claude.ai login or rate limits for their products, including agents built on the Claude Agent SDK. Use the API key authentication methods..." The SDK "runs the Claude Code binary" (same page), and the quickstart (https://code.claude.com/docs/en/agent-sdk/quickstart) **[verified]** tells you to set `ANTHROPIC_API_KEY` but says nothing against an existing login. Branding: do not call your product "Claude Code" (overview page, **[verified]**).

Official plan-usage article (https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan) **[verified]**:
- Update June 15, 2026: "We've paused the previously-announced changes to Claude Agent SDK usage. For now, nothing has changed: Claude Agent SDK, `claude -p`, and third-party app usage still draw from your subscription limits."
- Update Oct 7, 2026: "Nothing changes for your plan: when you're signed in with your Claude plan, the Claude Agent SDK and `claude -p` still draw from your subscription limits." Also: Max, Ultra and Team plans "now include monthly API credits" usable with "an API key from your linked Claude Console organization" for API, Managed Agents, Agent SDK and `claude -p`. Amount not stated on the page I read.

History **[unverified, press]**: Anthropic announced on 2026-05-13 a separate metered "Agent SDK credit" (Pro $20 / Max5x $100 / Max20x $200) for programmatic use effective June 15 (https://venturebeat.com/ai/anthropic-reinstates-openclaw-and-third-party-agent-usage-on-claude-subscriptions-with-a-catch/). It was paused on the due date (the official page above confirms the pause; New Stack coverage returned 403 to me). **This is the biggest policy risk: the metering can come back.** Design so a switch from subscription login to an API key / credits is a one-line config change.

**(a) CLI headless vs (b) SDK:** both are the same engine. The SDK spawns the bundled Claude Code binary (https://code.claude.com/docs/en/agent-sdk/overview, **[verified]**); headless docs say "run the CLI as a subprocess with `-p`" for other languages. Both authenticate with whatever `claude` is logged into (plan) unless `ANTHROPIC_API_KEY` is set - note: with an API key set, "Claude Code will use this API key... instead of your Claude subscription" (https://support.claude.com/en/articles/11145838-using-claude-code-with-your-pro-or-max-plan, **[verified]**), so **never export `ANTHROPIC_API_KEY` in the harness env** or you silently bill the API. A long-lived subscription token via `claude setup-token` / `CLAUDE_CODE_OAUTH_TOKEN` exists and "can only make model requests" (https://code.claude.com/docs/en/agent-sdk/claude-code-features, **[verified]**) - useful for headless boxes but you must not store it in a service you build for others.

**(c) Third-party harnesses (OpenCode etc.) in 2026 [unverified, press; policy text verified above]:** server-side blocks on non-Claude-Code clients using Pro/Max OAuth began ~Jan 9 2026; docs were rewritten ~Feb 19-20 stating use of subscription OAuth tokens "in any other product, tool, or service" violates Consumer Terms (https://www.theregister.com/2026/02/20/anthropic_clarifies_ban_third_party_claude_access - I read it; the quote is The Register's quoting of the older wording, the current page has been softened as quoted above); legal demands to OpenCode on ~Mar 19 and removal of its Anthropic OAuth support; OpenClaw cut off in early April, then partly reinstated through the SDK path with the credit scheme (VentureBeat link above). Lesson: **tools that wrap `claude` itself survive; tools that impersonate it get banned.** (Gray area: a harness that runs unattended 24/7 may exceed "ordinary, individual usage"; no published definition.)

### A2. Usage limits and caching

- Pro and Max have "a five-hour session limit and a weekly limit"; "shared across Claude and Claude Code"; Max and Ultra "also have a separate weekly limit for Fable"; verified Ultra accounts have a weekly limit but no five-hour window (https://support.claude.com/en/articles/11145838-using-claude-code-with-your-pro-or-max-plan, **[verified]**). If you hit the limit mid-reply Claude Code gets a small "wrap-up allowance" (same page).
- Multipliers (Max 5x / 20x vs Pro) and absolute token budgets: not published as numbers on pages I could read **[unverified]**; a search snippet reports Oct 2026 renaming (Max 5x -> "Max", 20x -> "Ultra") - unconfirmed. Treat limits as opaque; measure empirically with `/usage` and the `rate_limit` events.
- Model effect: Fable "Usage can bill to usage credits instead of your plan's included limits" - **avoid `fable` on subscription** (https://code.claude.com/docs/en/model-config, **[verified]**). Aliases today: `opus` = Opus 5.5, `sonnet` = Sonnet 5.5, `haiku` = Haiku 5.5; default effort `medium` on Opus/Sonnet/Haiku 5.5; levels low/medium/high/xhigh/max; thinking cannot be turned off on these models (costs page, https://code.claude.com/docs/en/costs, **[verified]**). The help center says model choice and effort level affect consumption but gives no ratios (https://support.claude.com/en/articles/9797557-usage-limit-best-practices, **[verified]**). Assume Opus 5.5 at high effort burns the weekly cap several times faster than Sonnet at medium **[unverified assumption]** and meter it.
- Subagents: each makes "its own requests on top of the main conversation's" and draws on plan usage (costs page, **[verified]**); agent teams ~7x tokens (same page). Opus 5 "delegates to subagents more readily" - cap with `CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH`, `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS` (https://code.claude.com/docs/en/agent-sdk/subagents, **[verified]**).
- Cache (https://code.claude.com/docs/en/prompt-caching, **[verified]**): the prefix is cached per model; on a subscription within plan usage the **main conversation gets a 1-hour TTL, everything else (subagents, compaction, forks) gets 5 minutes**; over the plan limit into credits it drops to 5m. Changing model invalidates the cache; changing effort keeps it on Opus/Sonnet/Haiku 5.5. Sessions in the same directory share cache; different directories do not. Knobs: `CLAUDE_CODE_PROMPT_CACHE_TTL`, `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`, `ENABLE_PROMPT_CACHING_1H`. Idle compaction can run on 1h-TTL sessions (`idleCompaction:false` to stop). Cache hit status is visible in `result.usage.cache_creation`.
  - Design meaning: long Kaggle "thinking" loops should be **few long-lived main sessions** with stable prefixes, not many short cold sessions; never swap model mid-session; keep subagent use rare or give them a 1h TTL.

### A3. How far can a harness control headless Claude Code?

All flags below from https://code.claude.com/docs/en/cli-reference and https://code.claude.com/docs/en/headless **[verified]** unless noted.

| Need | Mechanism |
|---|---|
| Full system prompt replacement | `--system-prompt` / `--system-prompt-file` ("Replaces the entire default prompt"). Side effect: no git status snapshot. Without the flag `claude -p` uses the full Claude Code prompt; the *SDK* defaults to a minimal prompt (modifying-system-prompts page). SDK TS also accepts an array with `SYSTEM_PROMPT_DYNAMIC_BOUNDARY` for cache-split. Recorded on first request and reused on resume unless `--system-prompt-snapshot off`. |
| Remove built-in tools | `--tools ""` (none) or `--tools "Read,Bash"`; `--disallowedTools "*"`/`"mcp__*"`. `--allowedTools` only pre-approves, it does not restrict. |
| Custom tools | MCP: `--mcp-config <json>` with `--strict-mcp-config`; SDK in-process MCP servers (`mcpServers`). With `-p`, startup waits for MCP servers up to `MCP_TIMEOUT` (30 s). MCP tool defs are deferred by default (tool search), so only names enter context. |
| Per-subagent model/effort | `--agents '{...}'` or file (v2.1.281+); `AgentDefinition` has `model` (alias or full ID), `effort`, `tools`, `disallowedTools`, `mcpServers`, `maxTurns`, `omitClaudeMd` (TS SDK), `skills`, `background`. Subagents start fresh: only the Agent-tool prompt string passes down (subagents page). |
| Structured output | `--output-format json --json-schema '{...}'` -> `structured_output` field; absent if the model did not produce valid output. |
| Streaming I/O | `--input-format stream-json --output-format stream-json --verbose [--include-partial-messages] [--replay-user-messages]`. Events: `system/init` (tools, MCP, plugins), `assistant/user` with `parent_tool_use_id` for subagents, `system/api_retry`, `result` (cost, usage, `permission_denials`). `--forward-subagent-text` for subagent text. |
| Resume / fork | `--resume <id|name|path.jsonl>`, `--continue`, `--fork-session`, `--session-id <uuid>` (you choose the ID), `--no-session-persistence`. Transcripts at `~/.claude/projects/<encoded-cwd>/*.jsonl`; SDK `listSessions/getSessionMessages`, `SessionStore` adapter to mirror transcripts. Forking branches history, not files. |
| Parallel sessions | Independent processes; one per worktree/dir. They share plan limits (and cache if same dir). |
| Memory / CLAUDE.md off | SDK `settingSources: []` (default loads user+project+local!), `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` / `autoMemoryEnabled:false`, `CLAUDE_CODE_DISABLE_ATTACHMENTS=1` (drops skill list, file-change notes, task nudges), `--disable-slash-commands`, `includeGitInstructions:false`, `--strict-mcp-config` + `disableClaudeAiConnectors:true` (claude.ai connectors load with a login), `CLAUDE_CONFIG_DIR=<empty dir>` to isolate `~/.claude.json` (source: claude-code-features and modifying-system-prompts pages). Managed policy settings load regardless. |
| Hooks | Programmatic callbacks (SDK) or `settings.json` hooks; `PreToolUse` can deny/rewrite, `UserPromptSubmit`/`PostToolUse` can inject `additionalContext` - this is the supported way to keep re-injecting the goal. |
| Safety rails | `--max-turns`, `--max-budget-usd` (client-side estimate), `--permission-mode dontAsk|acceptEdits`, `--permission-prompts none`, `--fallback-model`. |

**`--bare` is NOT usable on a subscription:** "In bare mode, Claude Code never reads OAuth credentials or the system keychain" and "bare mode doesn't use your subscription login" (headless page, **[verified]**). It needs `ANTHROPIC_API_KEY`, `apiKeyHelper`, or a cloud provider. So the lean-context recipe on a subscription is: custom `--system-prompt`, `--tools`, empty setting sources, disabled CLAUDE.md/memory/attachments, strict MCP. The docs say `--bare` "will become the default for `-p` in a future release" - **watch this**: if it becomes default, subscription headless may need an explicit opt-out; pin the CLI version (`DISABLE_AUTOUPDATER=1`, see cache page) and test upgrades.

Remaining context floor you cannot remove **[unverified size]**: tool JSON schemas for the tools you keep (Bash tool description still contains git/commit guidance unless `includeGitInstructions:false`), plus system-reminders. Measure with `OTEL_LOG_RAW_API_BODIES=file:<dir>` (documented in modifying-system-prompts page) and confirm what actually goes out.

---

## Part B - Harness architectures to learn from

### B4. Codex CLI (Rust, openai/codex)

- Workspace `codex-rs` is a large Cargo workspace; crate names include `core`, `exec`, `cli`, `app-server`, `app-server-protocol`, `exec-server`, `execpolicy`, `bwrap`, `process-hardening`, `network-proxy`, `apply-patch`, `config`, `hooks`, `memories`, `message-history`, `code-mode`, `otel` (https://github.com/openai/codex/tree/main/codex-rs - directory listing only, descriptions inferred; **[verified names, inferred roles]**).
- **App-server protocol** (https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md, **[verified]**): JSON-RPC 2.0-style over local stdio (JSONL, one request per line) and WebSocket. Primitives: **Thread** (conversation), **Turn** (unit of work), **Item** (typed event, same shape live and in history). Methods: `initialize`, `thread/start|resume|fork|read|list|search|revert|archive`, `turn/start`, `turn/steer`, `review/start`, `command/exec`, `model/list`. Server-pushed notifications (`thread/started`, `turn/completed`...). The Codex TUI, desktop app and `exec` embed or talk to this one core - UI is a thin client.
- **exec mode** (https://learn.chatgpt.com/docs/non-interactive-mode, **[verified]**): progress to stderr, final message to stdout; `--json` JSONL events (`thread.started`, `turn.started`, `item.*`, `turn.completed`); `--output-schema`; `--output-last-message`; `exec resume`; default read-only sandbox, `--sandbox workspace-write`.
- Sandbox: read-only/workspace-write/danger-full-access with approval policy. Crate names (`bwrap`, `process-hardening`, `execpolicy`) suggest bubblewrap on Linux plus policy rules **[unverified - the security doc page returned no content]**.
- **Borrow:** Thread/Turn/Item vocabulary, one core + many thin clients over JSON-RPC/stdio, items that are identical live and in history, `turn/steer` (inject guidance into a running turn). Do not use Codex itself (OpenAI model).

### B5. Other harnesses

- **OpenCode** (github.com/sst/opencode, now under `anomalyco`, ~230k stars, MIT; **[verified]** https://github.com/sst/opencode): built-in `build` (full) and read-only `plan` agents, `@general` subagent. Server exposes an OpenAPI 3.1 HTTP API (190 operations): sessions (`/api/session`, `fork`, `prompt` that queues without waiting, `interrupt`, `compact`, `revert`, `diff`, `context`), permissions, forms; live events via a log stream with `follow=true` (https://opencode.ai/docs/server/, **[verified]**). Borrow: queue-a-prompt-without-blocking, `interrupt`, `compact`, `context` inspection and `revert` as first-class API. Cautionary: its Anthropic OAuth plugin was the ban trigger (A1).
- **pi-mono / pi** (Mario Zechner; https://github.com/earendil-works/pi and https://mariozechner.at/posts/2025-11-30-pi-coding-agent/, **[verified]**): system prompt + tools "below 1000 tokens"; four tools (read/write/edit/bash); no MCP (13.7k-token Playwright example), no sub-agents ("opaque... poor context transfer"), no plan mode (plans are files), no to-dos (use TODO.md/PLAN.md), no permission prompts (run in a container); memory = AGENTS.md + files; gather context in a separate session that writes an artifact to seed a fresh one; full observability of every model interaction; documented session format; RPC/JSON modes and a TS SDK. Terminus-2 (tmux-only) ranks well on Terminal-Bench. **This is the closest philosophy to our "no drift" goal.** Borrow: files-as-memory, fresh sessions seeded by artifacts, tiny prompts, nothing hidden.
- **Hermes Agent** (Nous Research; https://github.com/NousResearch/hermes-agent, README only, **[verified]**): agent-curated memory with periodic "save what you learned" nudges, FTS5 search over past sessions with LLM summaries, `MEMORY.md`/`USER.md`, skills created autonomously after complex tasks and refined in use (agentskills.io format), `/compress`, isolated parallel subagents with per-subagent model, scripts calling tools over RPC so pipelines stay out of context, cron scheduler, batch trajectory generation. Borrow: post-task skill/lesson extraction (a Kaggle "what worked" notebook library), session search, cron-style unattended turns. Internals (compression algorithm) not documented on that page.
- **OpenHands** (docs.openhands.dev, legacy runtime page, **[verified, thin]**): EventStream between agent and runtime; action -> observation over REST to an executor inside a Docker sandbox (bash, browser, Jupyter). Condenser/microagents/delegation not covered by what I read **[unverified]**. Borrow: strict action/observation event log as the single source of truth.
- **Goose** (block/goose, Rust core; https://github.com/block/goose, **[verified]**): reusable Rust agent runtime (state machine, operations, tools, providers, context mgmt/compaction), MCP for extensions, `goose acp` subprocess so the desktop app talks to the backend over ACP, 85+ providers, bindings in Python/Kotlin. UI framework not confirmed. Borrow: Rust core crate + ACP boundary.

### B6. GUI front-ends driving Claude Code

- **opcode** (formerly Claudia; https://github.com/getAsterisk/opcode, **[verified]**): Tauri 2, Rust backend (`commands/`, `checkpoint/`, `process/`), React frontend, AGPL-3.0, requires `claude` on PATH; browses `~/.claude/projects/`, resumes sessions, checkpoint timeline/fork/diff, custom "agents" with prompt/model/permissions run as separate processes. The page did not state how it invokes `claude` **[unverified: assume subprocess + stream-json]**. Closest prior art to our Rust desktop app; AGPL means study, don't copy.
- **Zed / ACP**: ACP is "LSP for coding agents": JSON-RPC over stdio, agent as editor subprocess (https://agentclientprotocol.com/overview/introduction, **[verified]**; method names `session/new`, `session/prompt`, `session/update` are from memory **[unverified]**). `zed-industries/claude-code-acp` "implements an ACP agent by using the official Claude Agent SDK" and bundles/uses the `claude` CLI (https://github.com/zed-industries/claude-code-acp, **[verified]**; auth path not stated there). Zed, and ACP agents generally, thus ride the SDK -> `claude` route.
- Pattern across all: they do not call the API; they spawn `claude` (directly or via SDK) and parse stdio events. That is the tolerated pattern.

---

## Implications for Kaggle-harness

### Recommended way to drive Claude

**Rust core spawns `claude` as a child process per "worker" and speaks `stream-json` over stdin/stdout (the documented "run CLI as a subprocess" path).** This avoids a Node/Python runtime for the core, keeps the unmodified binary, and keeps subscription auth. Optionally use the TS/Python SDK in a sidecar if you need in-process hooks/MCP callbacks; both reach the same binary.

Baseline lean worker (one long-lived process per competition role):

```
claude -p --input-format stream-json --output-format stream-json --verbose \
  --include-partial-messages --replay-user-messages \
  --model opus --effort high \                       # per-role; sonnet+medium for cheap roles
  --system-prompt-file roles/<role>.md \             # our goal-anchored prompt, nothing else
  --tools "Bash,Read,Edit,Write" \                   # or "" + MCP only
  --strict-mcp-config --mcp-config harness-tools.json \  # our MCP: kaggle ops, goal/state, notes
  --setting-sources "" --disable-slash-commands \    # verify CLI accepts empty value; else --settings with a clean file
  --settings '{"includeGitInstructions":false,"autoMemoryEnabled":false,"disableClaudeAiConnectors":true,"idleCompaction":false,"attribution":{"commit":"","pr":""}}' \
  --session-id <uuid> --max-turns N \
  --permission-mode dontAsk --allowedTools "Bash(kaggle *)" "Read" ...
env: CLAUDE_CODE_DISABLE_CLAUDE_MDS=1 CLAUDE_CODE_DISABLE_AUTO_MEMORY=1 CLAUDE_CODE_DISABLE_ATTACHMENTS=1 \
     CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH=1 CLAUDE_CONFIG_DIR=<per-run dir> DISABLE_AUTOUPDATER=1
     (do NOT set ANTHROPIC_API_KEY; do NOT use --bare)
```
(`--setting-sources` with an empty string and `CLAUDE_CONFIG_DIR` isolation are inferred from docs; test them. `CLAUDE_CONFIG_DIR` may also strip the login - the login must be copied/linked into it **[unverified]**.)

For one-shot structured calls (planner, reviewer, scoring): `--output-format json --json-schema ... --no-session-persistence`.

### Anti-drift mechanics available from the engine
1. Own the system prompt (goal, metric, deadline, current best score) - the model never sees coding-agent boilerplate.
2. Re-inject the goal and live state every turn via a `UserPromptSubmit`/`PostToolUse` hook returning `additionalContext` (supported, cache-safe because it is appended).
3. Keep long-term state in files/MCP (pi-style TODO/PLAN/leaderboard notes); start fresh sessions seeded from a state artifact instead of resuming bloated ones; use `--resume`/`--fork-session` only for cheap branches.
4. Hard-bound each worker with `--max-turns`, `--max-budget-usd` (estimate only), subagent depth 1.
5. Keep roles non-coding where useful (analyst, strategist, critic) - the SDK/CLI no longer force the coding persona once the prompt is replaced.

### Risks
- **Policy:** unattended 2-3 parallel competitions around the clock may not count as "ordinary, individual usage"; enforcement "without prior notice". Mitigate: one account, no credential extraction, no multi-user serving, unmodified binary, throttle concurrency.
- **Billing flip:** Agent SDK / `claude -p` metering was announced then paused (May-Jun 2026) and can return; Oct 2026 added API credits for Max/Ultra/Team keyed to a Console org (amount unknown). Abstract auth; watch `result` events and the support article.
- **Limits are opaque** (5h + weekly, shared with chat); Opus 5.5 high-effort loops may exhaust the week; no way to buy more without spend. Need a token/usage governor that downshifts to Sonnet/Haiku and pauses until reset.
- **`--bare` becoming default** and CLI changes can alter lean-context behavior; pin versions.
- Fable and 1M-context on some models bill to credits; avoid.
- Prompt cache fragility: model switches, MCP tool-set changes and per-directory prefixes cause cold, expensive turns; subagents only get 5-min TTL.
- Parallel `claude` processes share `~/.claude` state unless isolated.

### Architecture ideas to borrow
1. **Codex:** one Rust core owning Thread/Turn/Item state; UI is a thin JSON-RPC client over stdio/WebSocket (so the desktop app, a CLI and a future web view all work); `turn/steer` for mid-run nudges; same item shape live and persisted.
2. **OpenCode:** HTTP/OpenAPI surface with queued prompts, `interrupt`, `compact`, `revert`, `context` inspection.
3. **pi:** tiny prompt, files as memory, artifact-seeded fresh sessions, nothing hidden from the user, documented session format.
4. **Hermes:** post-competition skill/lesson distillation, FTS search across past runs, cron-driven unattended turns.
5. **opcode/Goose:** Tauri/Rust shell around a subprocess agent; checkpoint timeline for fork/rollback; ACP as an optional adapter so other front-ends can attach.
6. **OpenHands:** append-only event stream as the single source of truth for replay, auditing drift, and the UI.
7. Add Kaggle-specific supervisor: a goal-guard process that diffs each worker's last N actions against the objective and injects corrections, plus a submission/leaderboard ledger the model cannot edit.
