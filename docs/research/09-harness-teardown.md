# 09 - Harness teardown: opencode, codex, pi, hermes, Claude Code

Date: 2026-11-28. Purpose: learn how existing agent harnesses handle context, state, compaction and goals, so Kaggle-harness can borrow the good parts and avoid drift/bloat.

## Method and caveats

- **Craft Anything** (v0.6.1) was driven through `craft-anything-cli` (same tool set), because `core_target_open` and the formats tools were not exposed to this session's tool list after `enable_toolset`. Project files live outside the repo, in `/tmp/claude-1000/-home-nnmax-Desktop-kaggle-Kaggle-harness/49ec80fb-3873-4808-b999-b4711d9ba2f0/scratchpad/craft/harness.cany`.
- Claude Code was done first, in clean room. Every Craft Anything tool that touches the file (`core_target_open`, `core_target_triage`, `core_archive_show`, `core_packed_files_list`) refused with reason `clean_room`. I did not enable Deep mode for it. Its entry is therefore docs, `--help`, and file metadata (`ls`, `sha256sum`, `file`) only. No internals were read.
- For the four open-source targets I used `--deep` for single calls (not the persistent setting). Craft Anything gave packaging facts; the rest comes from public source (shallow clones in the scratchpad). Nothing was run beyond `--version`/`--help`. On-disk layouts are from directory names and source, not session contents.
- Token figures are chars/4 estimates, not measured. Source commits: opencode `68ea328` (repo now `anomalyco/opencode`), codex `372947d`, pi-mono `cdf7406`, hermes-agent `30bff5e`.

## Craft Anything evidence

| id | What |
|---|---|
| `ev_257af102a86c...6ebe` | opencode triage: 176 MB ELF x86_64, not stripped; byte strings show Bun v1.3.14 embedded (finding `fnd_1`) |
| `ev_06c08c6573d6...e008` | codex package inventory: 62 entries, native musl binaries (`codex` ~298 MB, `codex-code-mode-host` ~70 MB), `fnd_2` |
| `ev_6e26a148ae1f...9029` | pi inventory: 16,830 entries, 158 MB, 5.6k TS + 5k JS + 3.9k source maps, `fnd_3` |
| `ev_4db2ec11...6ad`, `ev_415e770c...2602` | hermes: `~/.local/bin/hermes` is a text wrapper; it `exec`s `~/.hermes/hermes-agent/.hermes/bin/hermes` (also a script). Version 0.23.4 from `--version`; install is a git checkout |
| (refusals) | Claude Code: four clean-room refusals, `details.reason = clean_room` (no id; error responses) |

Full ids are in the project ledger (`core_evidence_show`).

## Per-tool findings

### opencode 1.18.30 (TypeScript/Effect, Bun-compiled)
Source: https://github.com/anomalyco/opencode/blob/68ea328/ (paths below under `packages/core/src/`).

1. **Prompt.** Base `session/runner/prompt/system.txt` is ~1 KB (~260 tokens); Claude gets +300 chars (`anthropic.txt`). Guidance lines are added per tool only if the tool exists. `agent.system` replaces it wholesale. Dynamic context is not in the system prompt: a keyed "instructions" mechanism (`instructions/`) renders each source (date, env, skills, AGENTS.md/CLAUDE.md, MCP) once, then emits only a delta message when a value changes, with hashes in `instruction_state`. Nested instruction files are injected lazily when a tool touches them. Plan-mode and goal text come as `<system-update>` messages. Base + env ~1.5-2k tokens; tools ~3-5k.
2. **Tools.** ~13 core (shell, read, write, edit, patch, glob, grep, webfetch, websearch, todowrite, subagent, question, skill), ~30 with extras. Descriptions are inline in `tool/plugin/*.ts`. Filtered per agent by permission policy (`tool.ts` `Tool.snapshot`) and per model (`tool/model-policy.ts`: GPT-5+ gets `patch`, others get `edit`/`write`). Optional "code mode" folds tools into one `execute`.
3. **State.** SQLite `~/.local/share/opencode/opencode.db` (drizzle). Tables: `session_v2`, `session_message`, `session_part`, an `event` log projected into tables, `blob`, `instruction_*`, `permission`, `job`. Dir also has `snapshot/` (content-addressed git trees for undo), `tool-output/` (big outputs, capped 2000 lines/50 KiB, 7-day retention), `plans/`, `storage/` (v1 JSON).
4. **Compaction** (`session/compaction.ts`). Ceiling = window - max(15%, 16k). Background pre-compute starts 60k tokens early while the prompt cache is warm. Keeps ~15k recent tokens verbatim. Summary template: Objective, Requirements, Decisions, Work State, Next Move, Relevant Files (<=15), Important Context; incremental update prompt. Old history becomes one `<conversation-checkpoint>` user message. The first user message is not pinned. A separate `/goal` plugin with a judge holds the objective.
5. **Agents.** build, plan, general, explore (read-only), hidden compaction/title/summary. Plan mode = deny-edit permission rules + injected instruction. `subagent` tool runs a child session in the background, returns `<background-result>`. `todowrite` replaces the whole list.
6. **Split.** `packages/server` HTTP + SSE (`/event`, 15 s heartbeat), typed `packages/client`/`sdk`, TUI/app/desktop clients, a new Rust TUI (`cli-rs`) over HTTP, ACP in `cli/src/acp/`. Client finds a running service via a registration file or spawns `opencode serve --service`.

### codex 0.170.0 (Rust, ~140 crates)
Source: https://github.com/openai/codex/blob/372947d/codex-rs/. npm package is a Node shim over a 298 MB musl binary (`ev_06c0...`).

1. **Prompt.** Per-model `instructions_template` in `models-manager/models.json` (~17-21 KB, ~4.4-5.2k tokens), plus sub-templates (approvals, permissions, collaboration modes). AGENTS.md walks project root to cwd, concatenated under a 32 KiB cap (`core/src/agents_md.rs`), sent as a user message in `<INSTRUCTIONS>`. A "world state" system (`core/src/context/world_state/`) keeps sections (AGENTS.md, env, permissions, collab mode, tools, plugins) snapshotted in the rollout and re-sends only diffs with "replaces previous" wording. Contextual fragments carry kind metadata so synthetic context is distinguishable from real user text.
2. **Tools.** ~20-25: `exec_command`/`write_stdin`, `apply_patch` (freeform, Lark grammar), `update_plan`, `view_image`, `spawn_agent`/`send_message`/`wait_agent`/..., `memory`, `tool_search`, `get_context_remaining`, `new_context_window`. Newest models use `code_mode_only` (most tools behind one code surface).
3. **State.** `~/.codex/sessions/rollout-<ts>-<thread>.jsonl` (items: SessionMeta, ResponseItem, Compacted, TurnContext, WorldState, TokenUsageRecord...), `history.jsonl` (one line per user message), several SQLite files (`state_5`, `logs_2`, `memories_1`, `goals_1`, `queue_1`, `thread_history_1`), `config.toml` layered, `memories/` (two-phase background extraction/consolidation), `skills/`, `rules/`. Observed by name: `thread_history_1.sqlite` is the largest file (~477 MB).
4. **Compaction.** Triggers at ~90% window. A ~100-token "handoff summary" prompt; history rebuilt from the last ~20k tokens of user messages + summary, then initial context (AGENTS.md, env, permissions) is re-injected. Remote (server-side) compaction exists; token-budget mode can start a fresh context window.
5. **Agents.** Multi-agent v2 tools with `max_depth` and concurrency limits, orchestrator template, one-shot review threads (`review/start`), a "guardian" auto-reviewer, a goals feature.
6. **Split.** `codex app-server`: JSON-RPC with `thread/start|resume|fork|compact/start|revert`, `turn/start|steer|interrupt`, `review/start`, `fs/*`, `command/exec`; notifications `turn/started|completed`, `turn/plan/updated`, `turn/diff/updated`; typed items (UserMessage, AgentMessage, Plan, CommandExecution, FileChange, ContextCompaction...). `codex exec` is headless; `debug prompt-input` prints the assembled prompt.

### pi 1.5.0 (TypeScript, `earendil-works/pi`, a.k.a. badlogic/pi-mono)
Source: https://github.com/badlogic/pi-mono/blob/cdf7406/packages/coding-agent/.

1. **Prompt.** `core/system-prompt.ts` builds named XML sections (preamble, tools, rules, docs, project_context, skills, cwd, extensions). Sections are diffed and patched into the transcript on change. `SYSTEM.md` replaces and `APPEND_SYSTEM.md` appends. No built-in memory injection. Base ~2k tokens with 4 tools, plus AGENTS.md and a skills index.
2. **Tools.** 7 built-in (read, bash, edit, write, grep, find, ls), only 4 on by default. Extras via extensions, MCP package, and "codemode" (model writes a QuickJS script; only its output returns).
3. **State.** `~/.pi/agent/sessions/--<cwd>--/<ts>_<id>.jsonl`: an append-only tree (`id`/`parentId`), entry types message, compaction, branch_summary, context_edit, usage, label, custom (`docs/session-format.md`). Branching happens in one file; `/tree` navigates.
4. **Compaction** (`core/compaction/compaction.ts`). Trigger window - 16,384; keeps ~20k recent tokens, `firstKeptEntryId` records the cut. Fixed summary format: Goal, Constraints, Progress, Key Decisions, Next Steps, Critical Context; an update prompt merges into `<previous-summary>` so Goal persists across repeated compactions. Full history stays on disk.
5. **Agents.** Subagents, todo and plan mode are example extensions, not core. Skills are SKILL.md files listed in `<available_skills>`.
6. **Split.** `pi --mode rpc`: JSONL commands/events over stdio (`docs/rpc.md`); in-process SDK; JSON event mode. No daemon.

### hermes 0.23.4 (Nous Research, Python)
Source: https://github.com/NousResearch/hermes-agent/blob/30bff5e/. Wrapper `~/.local/bin/hermes` -> `~/.hermes/hermes-agent/.hermes/bin/hermes` (`ev_4db2...`, `ev_415e...`).

1. **Prompt.** `agent/system_prompt.py` builds three cache tiers: stable (identity/SOUL.md, tool guidance, per-model enforcement blocks), context (AGENTS.md, workspace snapshot), volatile (skills index, MEMORY.md/USER.md, timestamp). Built once, rebuilt only after compression. Memory caps: 2,200 chars (memory), 1,375 (user profile). Prompt several k tokens; schemas for ~40+ tools an estimated 10-20k (not measured).
2. **Tools.** 53 registrations; `_HERMES_CORE_TOOLS` ~44 (terminal, patch, browser_*, kanban_*, delegate_task, todo_list, memory, session_search, skill_*, execute_code, cron...), platform bundles in `toolsets.py`, optional deferred tool search.
3. **State.** `~/.hermes/state.db` (SQLite + FTS), `kanban.db`, `memories/MEMORY.md` + `USER.md`, `skills/<cat>/<name>/SKILL.md`, `config.yaml`, `SOUL.md`, `cron/`, `gateway/`.
4. **Compaction** (`agent/context_compressor.py`). Threshold 0.75 default (example config 0.50). Protects first 3 and last N messages, prunes old tool output first, a cheap auxiliary model summarizes the middle, later summaries update earlier ones. Summary prefix says it is reference only and the latest user message wins. Deterministic fallback if the summarizer fails. Todo list is re-injected afterward.
5. **Agents.** `delegate_task` (depth 1, up to 10 children, async variants), kanban tools, self-written skills via `skill_manage`, curator process.
6. **Split.** Multi-frontend: messaging `gateway/`, `tui_gateway/`, ACP adapter, API server.

### Claude Code 2.1.332 (closed source; outside view only)

- **Packaging** (observed from file metadata, not contents): one 383.7 MB dynamically linked, non-stripped x86-64 ELF at `~/.local/share/claude/versions/2.1.332` (sha256 `a2df1f41...1d026`); older 2.1.328 sits beside it. The docs say the SDK launches the same binary as a subprocess (https://code.claude.com/docs/en/agent-sdk/overview). I did not look inside, so the runtime it embeds is unverified.
- **Headless/SDK** (`--help`, https://code.claude.com/docs/en/headless): `-p`, `--output-format text|json|stream-json`, `--input-format stream-json`, `--json-schema`, `--max-budget-usd`, `--session-id`, `--resume`, `--fork-session`, `--no-session-persistence`, `--permission-prompts none`, `--agents <json>`, `--include-hook-events`, `--bg` background sessions. Agent SDK (TS/Python) wraps the binary with a control protocol (interrupt, setModel, canUseTool).
- **Context controls** (all in `--help`): `--system-prompt`, `--append-system-prompt`, `--exclude-dynamic-system-prompt-sections` (moves cwd/env/git into the first user message for cache reuse), `--system-prompt-snapshot` (render prompt once per conversation, reuse until compaction), `--tools ""|default|list`, `--allowedTools`/`--disallowedTools`, `--bare` (no hooks, CLAUDE.md, memory, plugins), `--safe-mode`, `--restricted`, `--settings`, `--setting-sources`, `--strict-mcp-config`, `--autocompact`, `--disable-slash-commands`. Docs: 34 hook events including `PreCompact`/`PostCompact`; CLAUDE.md hierarchy with `@imports`; skills load descriptions first, bodies on demand; MCP tools deferred behind a ToolSearch tool (https://code.claude.com/docs/en/mcp).
- **Subagents** (https://code.claude.com/docs/en/sub-agents): markdown + YAML frontmatter; fresh context with own prompt, tool allowlist, model, optional worktree isolation; only a summary returns. Tasks tools replace TodoWrite; plan mode writes a plan file that is re-injected after compaction.
- **Compaction** (https://code.claude.com/docs/en/context-window): conversation is summarized; CLAUDE.md, auto-memory, skill descriptions and the plan file are re-read from disk; up to 5 recent files re-read; "Compact Instructions" in CLAUDE.md steers the summary; `/compact <instructions>`; window configurable (>=100k).
- **Sessions**: `~/.claude/projects/<cwd-with-dashes>/<session-id>.jsonl`, one JSON object per line; docs say the entry format is internal and changes by version, so read via `-p --output-format json`, hooks' `transcript_path`, or the SDK (https://code.claude.com/docs/en/claude-directory). Subagent transcripts and spilled tool output sit in per-session subfolders; file checkpoints in `~/.claude/file-history/`; default 30-day cleanup.
- **Subscription use** (https://code.claude.com/docs/en/authentication, https://code.claude.com/docs/en/legal-and-compliance, https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan): `claude -p` works with the user's own `/login` OAuth credentials and draws on plan limits (5-hour and weekly windows). `ANTHROPIC_API_KEY`, if set, silently overrides it; `--bare` ignores OAuth. Docs say plan limits assume ordinary individual use; products built for others should use API keys; routing other people's requests through plan credentials is not allowed. A personal harness driving the unmodified binary on the user's own login is the documented-OK shape. As of the June 2026 notice, planned SDK-usage changes are paused, so this policy could still move.

## Comparison table

| | opencode 1.18.30 | codex 0.170.0 | pi 1.5.0 | hermes 0.23.4 | Claude Code 2.1.332 |
|---|---|---|---|---|---|
| Packaging | Bun-compiled ELF, 176 MB | npm shim + 298 MB Rust musl binary | Node package, 158 MB | Python git checkout, shell wrapper | 384 MB ELF (contents not examined) |
| Base prompt | ~1.1 KB (Claude) + tool guidance | 17-21 KB per-model | ~3 KB + 4 tools | several k tokens, 3 cache tiers | not published |
| Tools (default) | ~13 core / ~30 | ~20-25 | 4 of 7 | ~44 core / 53 | n/a (deferred MCP tool search) |
| Per-turn context | keyed instruction deltas | world-state diffs | section diffs | built once, rebuilt on compaction | reminders; snapshot option |
| Session store | SQLite + event log | JSONL rollouts + ~8 SQLite | JSONL tree | SQLite + FTS | JSONL per session |
| Compaction | ceiling - 16k; bg pre-compute; 15k tail | 90%; 100-token prompt; 20k user tail; remote | window - 16k; 20k tail; iterative Goal summary | 0.75; aux-model; "latest user wins" | auto; CLAUDE.md + plan re-read |
| Goal protection | Objective section + `/goal` judge | summary + re-injected context; goals feature | Goal heading in update-in-place summary | reference-only framing; todo re-injected | CLAUDE.md/plan file survive |
| Subagents | background child session | spawn/wait tools, depth limits | extension only | delegate_task, kanban | frontmatter agents, fresh context |
| Planning | todowrite + plan agent | `update_plan` | extension | `todo_list` | task tools + plan mode |
| Protocol | HTTP + SSE, ACP | app-server JSON-RPC | stdio JSONL RPC | gateway, ACP, API | stream-json + SDK control protocol |

## Ideas to borrow

1. **Pin the goal outside the transcript.** Every compactor here loses the original goal to some degree (opencode doesn't pin the first message; pi relies on a Goal heading). Store the competition brief, metric and rules as a file the harness re-injects verbatim each turn or after every compaction (Claude Code re-reads CLAUDE.md and the plan file; codex re-runs initial-context assembly).
2. **Delta-only context** (codex world state, opencode keyed instructions, pi section diffs): render each context source once, emit only changes, tag synthetic content so it never looks like user intent.
3. **Tiered, cache-stable prompt** (hermes tiers, Claude Code's dynamic-section flag and prompt snapshot): stable identity/rules first, volatile data last or in the first user message.
4. **Small base prompt + on-demand skills.** opencode ships ~260 tokens of base prompt; Claude Code and pi load skill bodies only when invoked.
5. **Iterative structured summaries** with fixed headings (pi, opencode) and a "latest user message wins / reference only" frame (hermes) to stop resuming stale tasks. Re-inject the todo/plan list afterward (hermes, Claude Code).
6. **Compact early, in the background**, while the cache is warm (opencode); retain a verbatim tail of ~15-20k tokens.
7. **Large outputs to files, bounded tail in context** (opencode `tool-output/`, Claude Code `tool-results/`). Fits Kaggle logs and dataframes.
8. **Append-only event log + SQL index** (codex rollouts, opencode `event` table, pi tree). Cheap resume, fork, audit; never mutate history.
9. **Subagents with fresh context returning only a summary** (Claude Code, opencode); cap depth and concurrency (codex, hermes).
10. **Plan mode as permission rules plus a short injected note** (opencode) rather than a separate code path; a judge-based goal check (opencode `/goal`) suits "did we actually beat the baseline".
11. **Thin core/UI split**: JSON-RPC threads/turns/items (codex app-server) or JSONL over stdio (pi RPC) - ideal for a Rust desktop client. A `debug prompt-input` command (codex) makes the exact context inspectable.
12. **Drive Claude via `claude -p --output-format stream-json` or the Agent SDK**, with `--tools`, `--system-prompt`, `--bare`/`--setting-sources` so no inherited user config leaks in. Note `--bare` ignores OAuth, so for subscription use prefer `--setting-sources`/`--safe-mode`/explicit `--tools` over `--bare`, and ensure `ANTHROPIC_API_KEY` is unset.

## Anti-patterns that cause drift or bloat

1. **Coding-first identity baked into the base prompt** (codex's 17-24 KB per-model prompts, Claude Code's default prompt): narrows the model to editing repos. Replace, don't append (`--system-prompt`).
2. **Huge prompts and tool surfaces**: hermes ~44-53 tools and a long prompt, codex 650 KB model catalog and layered developer messages. Every turn pays for them.
3. **Unpinned goal**: opencode's first user message is dropped at compaction; pi's Goal depends on the summarizer. Repeated summarize-the-summary erodes the objective.
4. **No tool-result pruning before compaction** (opencode): old outputs linger. Prune or spill early.
5. **Per-model prompt forks maintained by hand** (opencode, codex legacy matchers): they drift apart and rot.
6. **Incident-driven guidance blocks** (hermes) and **self-written memory/skills** (hermes `skill_manage`, codex memory pipeline): unreviewed text accumulates and can contradict the task. Memory needs caps (hermes 2.2 KB) and review.
7. **Unbounded stores**: codex `thread_history_1.sqlite` ~477 MB; opencode instruction-delta history grows until compaction.
8. **Ambient config inheritance**: Claude Code loads user CLAUDE.md, hooks, plugins, memory unless isolated; sessions embed all of it. Run harness agents with explicit isolation flags.
9. **Summaries that resume stale work** without a "latest instruction wins" guard (hermes fixed this explicitly).
10. **Parsing a vendor's internal transcript format**: Claude Code's docs say it changes between versions. Use stream-json/SDK events instead.

## Open items

- Craft Anything clean-room offers no tool that reads a closed binary from outside beyond file metadata; Claude Code's embedded runtime stays unverified (recorded as a limit, not guessed).
- Tool-schema token counts are estimates; none of these were measured with a tokenizer or a live request.
- The Craft Anything MCP open/formats tools were not visible in this session, so the CLI was used; evidence ids come from the same project ledger.
