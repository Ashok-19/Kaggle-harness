# Own agent loop, with code mode

Status: built in 0.1.26 (1 Dec 2026), off by default. Revision 2: `claude` keeps the conversation and sends the requests; the harness defines and runs every tool and sets context clearing.

## Using it

- **Defaults (wave 2, T5).** Every role runs on the own engine. Code mode is on for the strategist and the researcher only. The auditor gets a minimal tool set: `result_card`, `verdict_submit` and `cv_change_propose`, plus Read and Grep, with no code mode. Goal and plan are already in its brief.
  - Evidence: the own engine matched quality with 35–58% fewer tokens (Benchmarks below), and code mode won 2 of 2 on the long A/B with the strategist role.
  - An explicit setting in `<hk_home>/engine.json` always wins over a default.
  - After the flip, run `live_own_loop_smoke` and `live_bench_kaggle` (`HK_AB_ENGINE=own`) once.
- **Switch a role:** `hk engine <role> claude` moves it back to Claude Code's loop from its next run; `hk engine <role> own` returns it to the own engine.
- **Code mode:** `hk engine <role> code-on` (or `code-off`). It only takes effect on the own engine.
- **Automatic fallback:** a run that fails the init check moves its role back to `claude`, with a note in the run's `limits.txt`.
- **A/B:** every charge in `tokens.jsonl` records its `engine`.
- **Live tests** (`cargo test --bin hk -- --ignored live_own_loop`) run Haiku through the real `claude`, the jails and the cgroup scope, with test-only usage caps in the scratch harness home:
  - `live_own_loop_smoke`: tools, plus a check that `~/.claude` is hidden from Bash.
  - `live_own_loop_web_search`: a search, then a tool call.
  - `live_own_loop_code_mode`: one script over 8 files.
  - `live_long_ab` (`HK_AB_MODE=normal|code`, `HK_AB_RUNS`, `HK_AB_OUT`): the long-session A/B.

## As built (revision 2)

- **Two processes per run.**
  - `hk exec-server` runs the tools in the own jail inside the run's cgroup scope. That jail hides `~/.claude` and `~/.claude.json` and binds no socket.
  - `claude -p` runs in the claude jail with `--tools ''`, `--disable-slash-commands`, `--include-partial-messages` and one MCP server, `hk tool-bridge`. The bridge forwards each call over `<run_dir>/tools.sock` to the worker's task, which runs it through `Run::tool`.
- **Tool calls.** `claude` sends MCP calls one at a time.
  - **Gate:** a call runs only after the stream has shown the `tool_use` that made it.
  - **Held results:** its result goes back only after that message's `message_stop` plus 300 ms. `claude` runs tools while a reply still streams and sends the next request only when every result is back. So a rate event on that reply (an overage) is read first.
  - **On any stop:** results stay unanswered and `claude` is killed.
  - **Checks before each call:** the usage governor and the global overage stop.
- **Concurrency (review B2, Dec 2026):**
  - The running tool call is polled inside the same loop as `claude`'s stream, the socket and a 100 ms tick. Overage, the usage governor, preemption and the deadline therefore stop a session in the middle of a tool call. The call is dropped unanswered, and bwrap's pid namespace takes the command's processes down with it.
  - Socket reads happen in their own tasks.
  - A result waiting for `message_stop` is released after 10 s if that never arrives, and the transcript logs `held_release`.
- **Bounded memory (review B5):** command output keeps 2 MB in RAM and spills up to 16 MB to `/tmp/hk-out`. Read streams the file, capped at `READ_CAP` per reply. The sha is computed in a streamed pass.
- **Long sessions.** `context_management` in `CLAUDE_CODE_EXTRA_BODY` clears old tool results on Anthropic's side.
  - It triggers at 75% of the role's ceiling, keeps the last 6 tool uses and must free at least 50% of the ceiling. Below that, a clear re-writes more than a restart rebuilds.
  - Goal and plan results are excluded. The model's own calls are never cleared (`clear_tool_inputs: false`): when they were, Haiku started writing the placeholder text instead of calling tools.
  - A drop in context between calls marks a clear. The harness then forgets file reads and repeat pointers and tells the model once, in the next tool result.
  - Over the ceiling, the run stops with `context_ceiling` and restarts from the checkpoint, as on the claude engine.
  - `hk engine <role> clear-off` turns clearing off for a role.
  - No Claude Code compaction.
- **Tool results.** A result over 20,000 characters, from any tool except Read, is saved to `/tmp/hk-out/result-N.txt` in the tool jail. The model gets a 3,000-character preview and the path. This matches Claude Code's large-output handling; Read pages itself at 60,000 characters. `MAX_MCP_OUTPUT_TOKENS` is raised so `claude` never diverts a result to `~/.claude`, which the jail hides.
- **Grep** matches Claude Code's: up to 1,000 lines by default (up to 20,000), `offset`, `-A`/`-B`/`-C`, `type`, `multiline`, and globs with `[...]` and `{a,b}`.
- **`claude`'s jail** runs in a limited scope of its own, next to the tool jail's scope.
- **Transcript.** It is `claude`'s stream without the partial-message events, with built-ins under their plain names (`Bash`, `Read`, `hk_script`).
- **Gone:** the replay transport (`transport.rs`), the harness-side conversation store and `clear_old`.

## Benchmarks (1 Dec 2026)

Driver: `live_bench_kaggle` and `live_long_ab` (`HK_AB_ENGINE` own|claude, `HK_AB_MODE` normal|code, `HK_AB_CLEAR`, `HK_AB_MODEL`, `HK_AB_EFFORT`). Both engines get the same tools and prompts. A run that stops at the ceiling restarts from the files.

**Tabular task** (fix a buggy baseline, avoid a leaky column; holdout AUC; best possible 0.861, plain boosting 0.831, with the leak 0.698):

| Model | Claude engine | Own engine | Own + code mode | Own engine's tokens |
|---|---|---|---|---|
| Haiku 5.5 low (3 runs each) | 0.849 | 0.848 | 0.847 | 35% fewer |
| Sonnet 5.5 medium (3 runs each) | 0.839 | 0.841 | n/a | 58% fewer |

Every run dropped the leak. Within a model, all runs settled on the same solution.

**Audit task** (800 or 400 runs to summarise, a report, a bug fix; 2–12M tokens a run). Cost-weighted usage counts cache reads at 0.1x and 1-hour cache writes at 2x.

| Arm | Completed runs | Report / summaries | Cost-weighted per run |
|---|---|---|---|
| Claude engine, 800 runs | 1 of 2 | 9/9, 800/800 | 2.28M |
| Own, clearing at 30%, 800 runs (after the Grep fix) | 1 of 2 | 9/9, 800/800 | 3.07M |
| Own, clearing off, 800 runs | 1 of 2 | 9/9, 799/800 | 2.20M |
| Own + code mode, 800 runs | 2 of 2 | 9/9, 800/800 | 0.90M, 1.43M |
| Claude engine, 400 runs | 2 of 3 (1 crash) | 9/9, 399–400/400 | 1.11M, 0.94M |
| Own, clearing at 50%, 400 runs | 2 of 3 | 9/9, 399–400/400 | 1.07M, 1.23M |

- Haiku at low effort sometimes gives up on the hand-written files. This task gives no shell, so it is all hand work. It happened on both engines.
- **Found and fixed during the runs:**
  - Cleared tool inputs made Haiku imitate the placeholder.
  - An oversized Grep result was diverted by `claude` to `~/.claude`, out of the model's reach.
  - Grep paged at 200 lines, so the model read files one by one (8–12M tokens instead of about 5M).
  - Globs lacked `[...]`.
  - Repeat pointers outlived a clear.
  - The claude engine recorded no usage for a run killed at the ceiling.

## Why revision 2: `claude` sends, the harness runs every tool

**Why.** A 60-run calibration on the replay transport was correct (9/9) but got only 5% cache hits. `claude` adds its account-context reminder to the newest message on every call, so the replayed history never matches the previous request byte for byte, and the cache misses from the first message on. `claude` doesn't print the reminder, so the harness can't store the history as sent. At 10M tokens that is about 10x the usage.

**Probes (claude 2.1.332, Haiku low, scratchpad `native/`):**

| Probe | Result |
|---|---|
| `claude`'s own loop, `--tools ''`, one stub MCP server (Read, Write), 35 calls | 94% cache hits; each call wrote only the new ~2.5k tail. 1 h cache. |
| `CLAUDE_CODE_EXTRA_BODY.context_management` with `clear_tool_uses_20250919` (trigger 30k, keep 3, clear_at_least 15k) | Accepted with the subscription login. The context dropped back at every trigger; that call re-wrote the kept context (cache read 0, since a 1.4k system prompt is under Haiku's cache minimum), then hits again. The task was still correct. |
| Extra-body `tools` | Replaces the request's tool list entirely (the MCP tools vanished when only `web_search` was given). Listing `mcp__hk__Read` there plus `web_search`: the model used both, and `claude` dispatched `mcp__hk__Read` to the MCP server. So the harness writes every tool definition the model sees. |
| Rate events | Only 2 `rate_limit_event`s in 35 calls: `claude` sends one when the status changes, not per call. |

**Design.**
1. **Processes per run.** (a) `hk exec-server` in the own jail (hides `~/.claude`, no sockets) inside the cgroup scope, as now. (b) `claude -p` in the claude jail (today's `jail_args(spec, false)`), with `--tools ''`, `--input-format stream-json`, `--permission-mode dontAsk`, `--strict-mcp-config` and one MCP server: `hk tool-bridge --socket <run_dir>/tools.sock`. (c) The harness serves `tools.sock` (one JSON line per call) from the worker's tokio task.
2. **Tools.** The bridge lists the run's tools (`Read`, `Bash`, `Write`, `Edit`, `Glob`, `Grep`, `WebFetch`, `hk_script`, the role's hk tools) so `claude` registers them as `mcp__hk__<name>`. The extra body carries the same definitions (the harness's own descriptions), plus `web_search` when the role has a web budget. Each call runs through the existing `Run::tool` (guards, read-before-write, sha checks, budgets, exec jail, code mode). The transcript is rewritten so built-ins keep their plain names (`Bash`, `Read`), as downstream analysis expects.
3. **Long sessions.** The harness sets `context_management` in the extra body from the role's ceiling: trigger at 75%, keep the last 6 tool uses, `clear_at_least` 30% of the ceiling, `exclude_tools` for goal and plan tools, `clear_tool_inputs: false`: when inputs were cleared, Haiku began writing the placeholder text instead of calling tools (0/9 on the long A/B). Old thinking is not cleared: a sliding thinking clear changes the prefix on every call. The harness sees each clear as a context drop in the stream; it then forgets file reads (`hook_reset`) so files can be read again, and adds a one-line note to the next tool result. `DISABLE_AUTO_COMPACT=1`: no Claude Code compaction. Backstop: over the ceiling, stop with `context_ceiling` and restart from the checkpoint, as today.
4. **Usage.** The governor runs on every tool call: when it says pause, the harness stops `claude` and ends the run `usage_paused` (resumable with `--resume`, which keeps the cache warm within the hour). Overage on any `rate_limit_event` kills the run and stops dispatch, as today. With no per-call event, "no event means unknown" is dropped; `claude`'s own change events are what today's workers rely on.
5. **Web budget.** The tool list stays fixed for the session (changing it breaks the cache). The harness counts `server_tool_use` blocks. When the budget is spent it tells the model, and 2 searches past it the run ends.
6. **Fail-closed init.** `apiKeySource` none, `dontAsk`, tools exactly `mcp__hk__<run tools>`, only the `hk` MCP server, fast mode off.
7. **What goes.** The replay transport (`transport.rs`), the harness-side history and `clear_old`. `claude` keeps the message list and sends it; it has no tools of its own, no hooks, no compaction.

## History: the replay design (superseded)

Everything below describes the first version, where `claude` sent one request per call and the harness replayed the conversation. It was replaced because replay defeats prompt caching (see above).

## Goal

The harness runs the agent loop, the tools, the context and code mode itself, in Rust. The unmodified `claude` binary only sends one model request per call. No Claude Code loop, tools, compaction, permission system or hooks remain in a worker's work.

## What stays with `claude`, and why

- **Allowed route.** Only the unmodified `claude` binary, logged in with the user's own subscription, talks to Anthropic. It's the route Anthropic's terms allow.
  - No relay.
  - The harness never reads, stores or forwards the login.
  - No header or identity change.
  - Nothing pretends to be Claude Code.
- **Billing.** Usage draws from the same subscription pool as today's `claude -p` workers.

## Measured on `claude` 2.1.332 (1 Dec 2026, Haiku, scratchpad tests)

| Check | Result |
|---|---|
| History replay | Works when frames are sent one at a time. Each non-final user frame has `shouldQuery:false`, and the next frame waits for its zero-turn `result` ack. Sending all frames at once makes `claude` reorder them and swap a replayed tool result for "[Tool result missing due to internal error]". |
| One request per call | `--max-turns 1`, `--tools ''`, `--permission-mode dontAsk` and a stub MCP server that only lists tools. `claude` returns the model's `tool_use` unexecuted (the stub denies it), then stops with `error_max_turns`. The harness also kills it at the first complete assistant message. |
| Prompt caching | With a 15k-token system prompt, call 2 read 14,054 tokens from cache and wrote only the ~1.2k new tail. This held even with a new session id. Prompts under the model's cache minimum don't cache (expected). |
| Start-up | `init` in 0.41 s, first stream event in 1.6–2.2 s, about 250 MB peak RSS per call, freed when the call ends. |
| Web search | `web_search_20250305` passed as a server tool in `CLAUDE_CODE_EXTRA_BODY` runs inside the one request (`num_turns 1`, `server_tool_use.web_search_requests 1`). |
| What `claude` still adds | An `# Environment` block, a date line and an account-context reminder. Today's workers get the same; removing them would need a relay, which we don't use. |

## M0 probes on the real models (1 Dec 2026)

Driver: `probe.py` in the session scratchpad.

| Probe | Result | Rule for the transport |
|---|---|---|
| Sonnet medium and Opus high tool loop, with parallel `tool_use` replayed | Correct answers over 3 calls; each parallel call got its own result in one user frame. | Replay as tested. |
| Split events | An assistant message can arrive as several `assistant` events with one id. Rebuilding it from `stream_event` blocks (text, thinking with `signature_delta`, tool input JSON) matched the events. | Build the reply from stream blocks keyed by message id; store the blocks raw. |
| Thinking replay | Signed thinking blocks replay with no error. Context size and cache hits were the same with or without the replayed thinking, which fits Claude Code's default clearing of old thinking, the same as today's workers. Thinking text comes back hidden (signature only). | Replay as received. No regression from today. |
| Caching across calls | Opus: about 11.1k read and under 1k written per new turn. | Stable system prompt and tools; history only appended. |
| Output-limit cut-off | `claude` sent 4 requests despite `--max-turns 1`, then a `<synthetic>` error message. Order: `message_stop`, then `rate_limit_event`, then its own retry. | Kill right after the first message's `message_stop` plus `rate_limit_event`. Never run a cut `tool_use`. |
| Opus refusal | A safety filter refused one probe prompt (it asked to reveal hidden reasoning). `claude` made a second request, then a `<synthetic>` message. | Same kill rule. A refusal ends the run with its own subtype. |
| Bad model | Only a `<synthetic>` message with `error: model_not_found`; no `rate_limit_event`. | Accept only a reply with a `msg_` id, the requested model, `message_start` seen and no `error`. |
| Extra-body tools | `CLAUDE_CODE_EXTRA_BODY.tools` replaces the request's tools; the init event still shows the stub's list. | The harness builds the extra body itself: only `tools` (plus web search when allowed), from the role's list. |
| Init event | `apiKeySource: none`, `permissionMode: dontAsk`, fast mode off, built-in plugins only. | Keep today's fail-closed checks. |
| 8 concurrent calls | All correct in about 2.9 s each. The login was untouched. Per spawn, `claude` rewrites `~/.claude.json` (a counter) and touches one plugin file; no session files with `--no-session-persistence`. | A global start mutex for the 0.4 s start-up. |
| Network | 6 connections to Anthropic and 1 to a Google Cloud host per call; with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, 3 to Anthropic only, and `rate_limit_event` is still sent. | Set it on every call (today's workers should get it too). |
| Not exercised | Login refresh during concurrent starts (the token wasn't near expiry), and `pause_turn` from web search. | Start mutex. Any auth or refresh error stops all dispatch with no retry. `pause_turn` is resent. |

## Revisions after the review (these override the parts below)

1. **Reply assembly and kill rule** as in the probe table. A missing `rate_limit_event` within 5 s of `message_stop` means overage status is unknown, so dispatch pauses.
2. **Fail-closed init checks:** `apiKeySource == none`, `permissionMode`, no non-built-in plugins, `fastMode:false` in the per-call settings, and an extra-body key whitelist.
3. **One Claude slot and one cgroup scope per run, as today.**
   - The scope holds a long-lived exec jail that runs Bash and scripts on request, with the existing CPU, VRAM, disk and memory watchdogs.
   - The transport jail is a sibling inside it.
   - No per-call admission or `systemd-run`.
4. **Conversations stored by session id** (`ws/sessions/<sid>.jsonl`). Callers keep `spec.resume`, and the synthetic `system/init` carries `session_id` for `transcript_session`.
5. **Guards ported:**
   - `heavy_local_check`;
   - the error-signature loop stop;
   - the goal line after tool results (once per turn);
   - an immediate stop on `loop_detected`;
   - the 8,000-character Bash cap (not 30 KB);
   - an `is_error` result for unknown tools;
   - Write to a new file needs no prior Read;
   - background Bash refused (killed at the end of each call);
   - image and PDF Read refused with a clear message.
6. **Neither the exec jail nor the script jail can see `~/.claude` or `~/.claude.json`.** No harness socket in any jail.
7. **No 60% clearing.** Tool output is capped when it enters the context. At the ceiling, choose between today's checkpoint restart and clearing.
8. **Stop reasons:**
   - `max_tokens` with a cut `tool_use`: an error result asking for a smaller step;
   - `pause_turn`: resend;
   - `refusal` and `model_context_window_exceeded`: end with their own subtype;
   - 529 and overload: back off for up to a few minutes, holding the slot;
   - a usage-limit stop: never retried.
9. **Preemption and OOM:**
   - A tool killed by eviction gets "interrupted by the harness, files may be partial" and is never re-run on its own.
   - An OOM in the transport is retried; an OOM in Bash is a tool error.
10. **WebFetch** goes through `html_clean`/`strip_injection` with SSRF checks (no private addresses; redirects re-checked).
11. **Code mode only for strategist and researcher, behind an A/B.** Nested calls count toward tool budgets and loop detection, not turns. Expected saving is about 2–5% of total spend; the experimenter sees about 0%.

## Parts

### 1. `transport.rs`: one model call

`call(conv, tools, model, effort, sid) -> Assistant | Error`:
- Spawns `claude -p` with:
  - `--input-format stream-json --output-format stream-json --verbose --include-partial-messages`;
  - `--tools '' --system-prompt-file --settings --setting-sources '' --strict-mcp-config --mcp-config`;
  - `--disable-slash-commands --max-turns 1 --permission-mode dontAsk --no-session-persistence`;
  - `--session-id <stable per conversation> --model --effort`.
- **Environment:**
  - `DISABLE_AUTO_COMPACT=1`, `DISABLE_COMPACT=1`;
  - `CLAUDE_CODE_MAX_RETRIES=0` (the harness owns retries);
  - `ENABLE_TOOL_SEARCH=false`;
  - `CLAUDE_CODE_DISABLE_FILE_MENTIONS=1`, `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`;
  - `CLAUDE_CODE_TOTAL_TOKENS_REMINDER=off`, `DISABLE_AUTOUPDATER=1`.
  - Every other `ANTHROPIC_*`/`CLAUDE_*` variable is dropped, as today.
- **Tool schemas** go two ways:
  - the stub server `hk inert --manifest <file>` lists them (the `hk` binary: lists tools, refuses every call);
  - `CLAUDE_CODE_EXTRA_BODY` (in the per-call `settings.json`) carries the same tools plus web search when the role and its budget allow it, with `max_uses` set to the remaining budget.
- **Replay** follows the protocol above. The final user frame is marked `text_not_typed`, so a turn starting with `/help` is never run as a command.
- **Reading the output.** The harness reads the stream until the first assistant message is complete (`message_stop`), then kills the process group.
  - It requires exactly one assistant message. Anything else is a transport error, retried once, then the run fails clearly.
  - The init event must list exactly the manifest's tools, with no built-ins. This fail-closed check is kept from today.
- **Readings.** Rate-limit events, the overage stop, `usage` (input, cache read and cache write) and the usage-limit stop are parsed as today, using `parse_rate_limit` and `overage_billing`. These keep feeding `charge.rs` and `usage.rs`.
- **Sandbox.** `claude` runs in a small jail with:
  - an empty cwd;
  - `~/.claude` (login) bound;
  - no work directory;
  - no harness socket;
  - its own cgroup scope with a memory cap.

  It has no tools, so it can't touch anything else.
- **Slots.** A call holds one Claude slot from the SlotBook for its duration, as now.

### 2. `agent.rs`: the loop

- **State.** The conversation is a list of native messages, assistant messages stored exactly as returned (thinking blocks and signatures replay unchanged).
  - It is appended to `run_dir/conversation.jsonl` after every step.
  - A crashed or preempted run resumes by reloading it; no `--resume` is needed.
- **Turn.** One model call. The loop:
  - runs the returned `tool_use` blocks through the dispatcher;
  - adds the results;
  - repeats until an assistant message has no `tool_use`.
- **Limits in code:**
  - `max_turns` (roles.rs);
  - the run timeout (with the adaptive throttle extension kept);
  - the context ceiling (checkpoint.rs);
  - usage and overage stops;
  - preemption.
- **`transcript.jsonl`.** It keeps today's stream-json event shapes (`system/init`, `assistant`, `user` with `tool_result`, `result`). The app, `checkpoint::mine_transcript`, `charge.rs` and the debug views keep working unchanged.
- **Interface.** `run_worker(spec) -> WorkerOutcome` keeps its signature. Callers don't change.

### 3. `tools/`: one dispatcher, every guard

Every call, direct or from a script, goes through `dispatch(ctx, call) -> ToolResult`. The checks run in this order:
1. role allow-list;
2. per-call guards that today run in the PreToolUse hook (`hook_pretool`): reread refusal, loop detection, web and paper read budgets, researcher URL allow-list;
3. path policy;
4. the tool;
5. output cap;
6. post-tool goal checks (today's goal hook).

The hook socket and `hook_reset` aren't needed: the guards are called in-process. That closes the security gap where a worker reached the socket from Bash.

**Tools** (model-facing names stay `Bash`, `Read`, `Edit`, `Write`, `Glob`, `Grep`, `WebFetch`, `WebSearch`, plus `mcp__hk__*`, so prompts barely change):
- **Bash.** Runs in the worker jail: today's bwrap mounts, cgroup limits and hidden paths, minus `claude`.
  - Timeouts come from `limits.local` (`bash_default_ms`, `bash_max_ms`).
  - Output beyond 30 KB keeps its head and tail; the full text goes to a file under the run directory, and the reply names it.
  - The jail has no harness socket.
- **Read, Write, Edit, Glob, Grep.** In Rust. Paths are resolved after symlinks and checked against `writable`, `readonly`, `hidden`, the deny roots and `~/.claude/.credentials.json`.
  - `Edit` and `Write` need a prior `Read` of the same content (sha check), as Claude Code does now.
  - `Read` has an offset and limit, numbers its lines, and has a size cap.
- **WebFetch.** Fetched by the harness, behind the existing allow-list (research/guards.rs), size cap and budget, with HTML converted to text. The full page isn't summarised by another model call; it's cut to a cap.
- **WebSearch.** The server tool above, sent only to roles that have it, with `max_uses` set to the remaining budget. Searches come back counted in `server_tool_use`.
- **`mcp__hk__*`.** Called in-process through `server.rs`'s existing handlers, with the same role checks.

### 4. Code mode: `hk_script`

- **Interface.** The tool takes Python. In the script, `tools.<name>(**args)` calls a tool through the dispatcher above, and `print()` output is what comes back (8 KB cap; the rest goes to a file).
- **What scripts may call.** Reading and running tools:
  - `Read`, `Glob`, `Grep`, `Bash`;
  - the read-only `mcp__hk__*` tools: `result_card`, `ledger_query`, `ideas_list`, `kaggle_read` and the like.

  Writing and state-changing tools stay direct-only, so every change shows up in the transcript as its own call: `Edit`, `Write`, `experiment_submit`, every `*_propose`/`*_record`/`verdict_submit`, and `adapter_write`.
- **Where the script runs.**
  - `python3 -I` in a bwrap jail with no network, an empty home and a tmpfs `/tmp`.
  - It has read-only views of what the role may read, inside the run's cgroup.
  - Its only channel to the harness is a pipe of JSON lines.
- **Limits.** At most 30 nested calls and 120 s per script. Nested calls count toward the run's turn and tool budgets, and toward loop detection.
- **Logging.** Each nested call is logged in the transcript with the script's id.
- **Switch.** Per role, on by default for experimenter, strategist, researcher and auditor once the A/B (below) shows a saving.

### 5. Context, owned by the harness

- **Clearing old results.** Tool results older than 8 turns and larger than 2 KB are replaced by a one-line stub ("Read of X at turn N, cleared; read again if needed"). The reread refusal lets the path be read again once its result has been cleared.
  - Clearing happens in batches, only when the context passes 60% of the role's ceiling, so the cached prefix breaks rarely instead of every turn.
- **At the ceiling.** The existing checkpoint and restart (checkpoint.rs): a new conversation starts from the checkpoint brief.
- **No summary call by default.** Checkpoints are built by the harness from state, not by a model.

### 6. What maps where

| Guard today | In the own loop |
|---|---|
| `init_check` (tool list fail-closed) | transport checks init tools == manifest, no built-ins |
| `settings.json` allow/deny, credential deny | dispatcher role list + path policy; `claude` has no tools |
| PreToolUse hook (`hook_pretool`) | dispatcher step 2, in-process |
| Goal hooks (SessionStart, UserPromptSubmit, PostToolUse; `mcp::goal_hook_plan`) | loop events calling the same function |
| bwrap jail and cgroup limits for the worker | Bash and scripts run in the same jail; `claude` in its own small jail |
| `BASH_*_TIMEOUT_MS` | Bash tool timeouts from `limits.local` |
| `--max-turns`, timeout, context ceiling, usage and overage stops, preemption | loop |
| MCP socket bound into the jail | gone |

### 7. Rollout and A/B

- **Switch.** A per-role `engine` setting, `claude` (today) or `own`, in roles config and the app's role screen. The default stays `claude` until each role passes its A/B.
- **Order:**
  1. digester and auditor (read-only);
  2. strategist and researcher;
  3. kickoff helper and adapter author;
  4. experimenter.
- **A/B.** `charge.rs` already records tokens, turns and wall time per run; it adds the engine as a dimension. A role moves to `own` when its runs cost no more and its outcomes (accepted experiments, audit verdicts) don't drop.
- **Self-test.** `hk doctor --engine` runs one Haiku call through the transport, about 2k tokens. The service runs the same check after a `claude` update (version change) before using `own`, and falls back to `claude` with an event when it fails.

## Risks

- **`claude` updates can change the replay protocol.** Mitigated by the fail-closed checks (one assistant message, init tool list, zero-turn acks), the version-change self-test and the per-role fallback.
- **About 250 MB and about 1.5 s of start-up per turn.** With today's slot caps (a few concurrent Claude calls), peak memory stays near 1 GB. Turns that wait on Kaggle kernels or Bash dominate wall time anyway.
- **Tool parity.** Workers are used to Claude Code's Read, Edit and Bash behaviour. Same names, the same argument shapes and the same old-string/new-string Edit semantics keep prompts and habits valid.
- **Thinking blocks** must replay byte-exact, so assistant messages are stored as received, never re-serialised from a typed struct.
