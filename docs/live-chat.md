# Live tab: a live chat per run

Status: built on branch `live-chat` (6 Dec 2026). An Opus agent critiqued the design before it was built. The UI choices were yours: one line per tool call, and a right-side run panel.

## Why

On casmi › Live, the adapter author's run (Opus, Claude Code engine) showed only a session divider and "Used 16 tools · 1 failed". Its transcript held:

- 493 `system/thinking_tokens` lines;
- 8 thinking blocks with hidden text (Opus 5.5 under Claude Code);
- 16 tool calls;
- no text.

The service had dropped the thinking, the tool inputs and the usage, and the app had folded the calls into one line.

## What you see

**The chat.** Each tool call is its own line: the tool name in bold, then a summary (`Bash  python train.py`). A click opens it:

- **Input:** the command, the file and the edit, or the code; other tools show indented JSON.
- **Result:** shown once it arrives. A failed call is marked "failed" in red and opens by itself.

Inputs and results come capped at 30 lines or 2 KB. "Show the full input" or "Show all · 12.4 KB" fetches the rest with `transcript.line`, up to 1 MB.

Thinking gets a line of its own:

- "Thought for 41s · not shown" when the model's thinking is hidden;
- otherwise "Thinking", which opens to the text.

The own engine's cleared tool results appear as a note.

**Under the chat:** what the run is doing between items, for example "Thinking · ~21k tokens" or "Running Bash · 40s".

**The run picker:**

- Live;
- each running run ("Adapter author · running since 6 Dec 09:07");
- every role run, newest first: adapter author, prior reader, strategist, auditor, researcher and so on;
- experiment workers.

Live follows one run. It moves to another live run only when the shown run has ended, or has written nothing for two minutes. Before, two live runs made it flip back and forth.

**The run panel** (right side, open by default; the panel button closes it):

- the role and state, the model, the effort and the engine (own engine or Claude Code);
- the context in use against the role's session limit, as a bar (a fresh session starts past the limit), with the model's window beside it;
- tokens in, out, cache read and cache write;
- turns, tool calls (how many failed), the start time and the elapsed time;
- the cost Claude Code reports;
- `limits.txt` as written;
- the recent results.

## Where the numbers come from

- **Live usage.** Each stream-json assistant line carries the usage from the start of its message, and every content block repeats it. So:
  - input, cache and context are counted once per message id;
  - output while running is an estimate ("≈"): message starts plus the `thinking_tokens` estimates;
  - the own engine logs a `system/usage` line at each `message_delta`, so its output is exact.
- **Final totals.** These come from the `result` line, including `modelUsage.contextWindow`.
- **Effort and engine.** These come from `run.json`, which `engine::run_worker` writes at spawn. For older runs, the engine is inferred from `mcp.json` (the tool bridge means the own engine), and the effort is unknown.
- **Stats cache.** One cache (≤ 32 runs) is keyed by path and inode. It advances over complete lines only and starts over when a file is replaced or shrinks. A `transcript.read` seeds it; the tail advances only runs already in it.
- **What the tail sends.** It sends stats with items, or alone when something the panel shows changed, at the precision the panel shows it.

## Protocol (all additions; old clients and services keep working)

- **`ItemBody` additions:**
  - `Thinking.ms`;
  - `ToolCall.input` and `input_more`;
  - `ToolResult.text` and `more`;
  - `Unknown` (`#[serde(other)]`): a newer service's item kind is skipped instead of failing the whole page.
- **`RunStats` and `Pulse`** come on `TranscriptPage.stats` and `TranscriptEvent.stats`.
- **`transcript.line {slug, run, offset, tool_use_id}`** returns `TranscriptLine {text, truncated}`.

## Performance

No timers were added. The panel and the status line redraw only when an update arrives that changes what they show. The elapsed time is recomputed then, not by a clock. The idle bench on Live stays at 0 frames.
