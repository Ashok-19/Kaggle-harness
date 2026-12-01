# Code mode for harness tools

Status: superseded by docs/own-loop.md. Code mode was built there (`hk_script`, on the own loop only), after the review below.

## Findings (1 Dec 2026)

- **Claude Code's Code Mode** (`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`, a `REPL` tool running JavaScript) is interactive-only. Tested with `claude -p` 2.1.332: no `REPL` tool appears, and the model falls back to Bash. Every harness worker runs headless, so it can't be switched on.
- **Pi, opencode and Cloudflare** expose MCP tools as a code API run by a small interpreter on the harness side. Every nested call goes through the same permission checks and handlers as a direct call (pi passes `parentToolCallId`). Only the script's printed or returned value reaches the model.
- **Published savings:**
  - Anthropic's programmatic tool calling: tokens -37%, with accuracy up 2.9 and 4.7 points.
  - Anthropic's MCP worked example: -98.7%.
  - Cloudflare: -99.9%, mostly from tool definitions.
  - Nobody publishes numbers for pi or opencode.
- **Where it helps:** when many tool calls return large outputs the model would otherwise read in full, and in multi-step fan-out. It doesn't help single calls.

## Where it fits this harness

Workers already script their local work through Bash (Python runs in their sandbox). The round trips code mode would save are the harness's own MCP tools, mostly in the planning roles:
- the strategist reads `ledger_query`, `result_card` × N, `ideas_list` and `tombstones_list`;
- the researcher reads `kaggle_read` × N (discussions, notebooks, write-ups), `paper_search` and `paper_read`;
- the auditor reads `result_card` and `ledger_query`.

Each call's full output enters the context today. A script could read 10 result cards and return a 6-line comparison.

## Design: one tool, `hk_script`

1. **Interface.** `hk_script(code)` takes Python. In the script, `tools.<name>(**args)` calls a harness MCP tool the role is allowed, and `print()` output is what comes back.
   - The tool's description lists the role's tools with one-line signatures, so no discovery round is needed.
   - Output is capped at 8 KB; the rest goes to a file in the run directory, and the reply names it.
2. **One dispatcher, every guard.** Each nested call goes through the same server function a direct call uses, with the same checks:
   - role authorisation;
   - per-run budgets (for example the `kaggle_analyze` and researcher output caps);
   - the call log and loop detection;
   - hooks' state;
   - async tools.

   Nested calls are charged to the run like direct calls, and each is logged with the script's parent id.
3. **Direct-only tools.** Tools that change state are refused inside scripts and stay on the hook-audited direct path:
   - `experiment_submit`, `idea_propose`, `plan_diff_propose` and `cv_change_propose`;
   - `verdict_submit` and every `*_record` tool;
   - `adapter_write`, `kaggle_analyze` and `analysis_run`.

   Scripts are for reading and filtering.
4. **No ambient access.**
   - The script runs in `python3 -I` inside bubblewrap: no network, an empty home, a tmpfs `/tmp`, read-only system libraries, and no harness files.
   - Its only channel to the harness is a pipe: one JSON line per call out, one reply in.
   - CPU, memory and process limits come from the existing job limits.
   - At most 30 nested calls and 120 s per script.
5. **Counting against limits.** A script counts as one turn, but its nested calls count toward the run's tool-call budget and loop detection, so a script can't do more work than the run is allowed.
6. **Audit and A/B.**
   - Every script and its nested calls go to the run's transcript log and the events (`hk_script`, with parent id, tools, bytes in and out).
   - `hk_script` is on a per-role switch, off by default.
   - The token accounting (`charge.rs`) compares runs with and without it by role: tokens, turns and wall time per run.

## Not in this design

- Wrapping the built-in Bash/Read/Edit tools: workers already script through Bash.
- JavaScript, or an embedded interpreter crate: Python in bubblewrap reuses the existing sandbox.
- Any change to the existing hooks or budgets.
