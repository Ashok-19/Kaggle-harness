# Token efficiency: no re-work, no useless calls, memory the model actually uses

The user's requirement: current harnesses waste tokens. Agents redo the same work from scratch, compaction is weak, and memory systems (SQLite or graph stores) are either not useful or not used the way they were meant to be. Agents also make many useless tool calls.

This design comes from an Opus review (2026-11-28) that measured our real worker transcripts and checked 29 primary sources from 2025–2026. In the usual way, every rule is enforced by harness code, not by prompts.

## Measured on the Titanic runs

| Role | Input tokens (cache-read share) | Output | Peak context | Tool calls | Cost |
|---|---|---|---|---|---|
| Experimenter (×4) | 36–62k (72–87%) | 1.6–4.0k | 10–15k | 3–4 | $0.044–0.081 |
| Strategist (Opus) | 114k (81%) | 5.0k | 22k | 11 | $0.295 |
| Auditor | 19k (47%) | 1.6k | 10k | 1 | $0.058 |

**Fixed prefix and cache.**
- The fixed prefix is about 6.1k tokens: our `system.md` is about 0.75k, and Claude Code's tool definitions plus our MCP tools make up about 5.4k.
- The 1-hour prompt cache works across runs.
- In short runs, about 75% of the cost is cache *writes*: each brief is written once and read only about 3 times.

**Wasted tool calls.**
- In experimenters, 38% of tool calls were wasted: orientation calls that re-derived the data layout, and re-reading the parent solution.
- In the strategist, 5 of 11 calls fetched state the harness could have put in the brief. 2 of its 4 Kaggle reads failed. One notebook was 61% of its tool output, and the in-memory cache means the next run pays for it again.

**The auditor is the model case.** Its brief contained everything it needed: 2 API calls, no exploration, a sound verdict.

**Bugs found.**
- Result cards were truncated from the *front*, which lost the acceptance result.
- 53% of every log tail was nbconvert warnings.
- The goal block appeared three times per run.

**A finding was lost.** e0005 confirmed i0003's pre-registered test (+0.028, P = 0.998), but it exists only in a log tail.

**No context ceiling in code.** The CLI reports a 1M-token window, so auto-compaction would fire far above our intended 100k ceiling.

## Design

### P0: before going live

1. **Deterministic briefs for each role.**
   - The harness puts in every brief what the model always reads first:
     - **Experimenter:** a data card (columns, dtypes, row counts, target balance, 3 sample rows) and the environment (packages local versus on Kaggle).
     - **Strategist:** a ledger rollup, champion lineage, queued ideas, tombstones and facts.
   - Competition-stable parts go in the cached system-prompt file.
2. **Parent pre-copy.**
   - The harness copies the parent's `solution.py` into the new experiment and gives a code map: functions, line numbers, engineered columns.
   - A PreToolUse hook refuses a second Read of an unchanged file.
3. **Typed facts store (`facts.jsonl`).** This is what stops re-deriving.
   - Each fact records its kind (data, CV, metric, transfer, env or method), the claim and value, its evidence (exp id plus the `HK_REPORT` key), its status and `superseded_by`.
   - The auditor proposes facts. The harness also writes them mechanically from `HK_REPORT` and acceptance output.
   - The harness accepts a fact only if its number appears in the cited evidence.
   - Pre-registered tests close automatically as confirmed or refuted.
   - Supersession is explicit and done by the harness. Benchmarks show memory agents are bad at overwriting stale facts.
4. **Clean cards and logs.**
   - Compact cards with a fixed field order, header first, field-level truncation.
   - Deterministic regexes strip known kernel noise.
   - The goal is injected at session start only on resume or compaction.
5. **A context ceiling the harness owns.**
   - The engine tracks context per call. Over the ceiling (experimenter about 80k, strategist about 120k), it stops at a tool boundary and restarts fresh from a checkpoint the harness writes itself. The checkpoint holds:
     - files with their shas
     - the submit and lint history and the local `HK_REPORT` lines
     - the debug chain (each error signature, then the diff stat of the attempted fix)
     - the budgets left
     - the model's last message, verbatim
   - No LLM summary is used. In ACE, a full LLM rewrite collapsed an 18k-token playbook to 122 tokens and accuracy dropped below baseline.
6. **Resume policy.** `--resume` only if the last call was under about 50 minutes ago and the context is under about 40k tokens. Otherwise restart fresh from the checkpoint; Anthropic's SDK docs call this more robust.
7. **Output caps and loop stops.**
   - Bash output is capped at about 8k, and MCP outputs are capped and paginated.
   - When the same error signature or the same command repeats 3 times, the worker gets a note listing the earlier attempts.
   - On the 4th time it stops: the run is recorded as `debug-failed: <signature>` and escalates to a stronger model.
8. **Persistent read cache with digests.**
   - Kaggle and paper reads are cached on disk, keyed by ref and version.
   - A repeat read returns the stored digest plus the adopt/reject notes; `full=true` gets the text again.
   - Failed refs are remembered for a day.

### P1

- **Tool budgets** per role and category. Example: strategist ≤ 8 Kaggle reads and ≤ 6 paper reads per run; experimenter ≤ 3 orientation calls. A soft notice comes at 1× the median, a hard refusal at 3×.
- **Cache stability.**
  - A test checks that the system-prompt and tool-list bytes are identical across spawns.
  - No changing values in tool descriptions.
  - Each competition's workers run back to back so the cache stays warm.
- **Component library.** When a champion is promoted, its modules are frozen as `hklib/<exp>_*.py` (pinned by sha). Briefs list the functions; children import them instead of rewriting.
- **Model routing by rule.**
  - **Opus:** the strategist; the experimenter on the first draft of a new family and after a loop escalation.
  - **Sonnet medium:** other experimenter runs and the auditor.
  - Logs and cards are handled by code, not a model.
- **Telemetry and regression check.**
  - `hk tokens` reports per role and competition: cost per scored experiment and per promotion, cache-read share, wasted calls, peak context, restarts.
  - A weekly 3-experiment Titanic canary fails if cost per experiment rises more than 20% or the cache share falls more than 5 points.
- **Spend ledger** (`charge.rs`, research item 10). `engine::run_worker` charges every Claude run (experimenter, strategist, auditor, researcher, digester, kickoff) to the competition owning its run dir, in `<ws>/tokens.jsonl` (append-only) plus `<ws>/tokens_rollup.json`, both under one file lock.
  - Weighted tokens: input-equivalent mass (uncached + 2 × cache write + 0.1 × cache read + 5 × output) × a model weight (Sonnet = 1). Weights are learned from five-hour utilisation deltas of solo runs (ratio of sums over the last 400 samples in `<hk_home>/token_weight_samples.jsonl`, at least 5 runs and 3 points per class); otherwise the default table: Opus 2, Sonnet 1, Haiku 0.05, Fable 4.
  - `hk tokens <slug>` adds score gain per dollar and per million weighted tokens by role, idea family and model class; `hk tokens --all` gives one line per competition. Runs older than the ledger are backfilled from transcripts.

### P2

- Haiku digests of notebooks and discussions, with their numbers regex-checked against the source.
- Cross-competition priors (L3).
- Cached feature artifacts on Kaggle.

### Deliberately not built

- **Model-queried memory.** No SQLite, graph or vector store the model is supposed to query. A plain filesystem agent beat Mem0 on LoCoMo (74% vs 68.5%). Agents rarely use memory tools as intended, and bad retrieved memories spread errors.
- **LLM-written summaries.** No rewritten running summaries and no self-edited playbooks.
- **Our own compactor** inside `claude -p`.
- **Embedding search** over transcripts.
- **Extra reminders.** No per-turn reminder text beyond one goal line.

### Targets

- Cache-read share of input: ≥ 85% for experimenters, ≥ 80% for the strategist.
- Zero re-reads of unchanged files.
- Zero orientation calls for facts already in the brief.
- At most 10% of tool calls error.
- Peak context at or below the ceiling.
- Tool output under 40% of peak context.

## Sources

| Source | What it supports |
|---|---|
| anthropic.com/engineering/effective-context-engineering-for-ai-agents | Accuracy degrades as the window fills; clearing old tool results is the gentlest compaction. |
| anthropic.com/news/context-management | Context editing cut tokens by 84%; memory plus editing gave +39%. |
| platform.claude.com/docs/en/build-with-claude/prompt-caching | 1-hour writes cost 2× and reads 0.1×; the order is tools → system → messages, and a tool change invalidates the cache. |
| code.claude.com/docs/en/agent-sdk/sessions | Passing captured state into a fresh session is often more robust than resuming. |
| arxiv.org/abs/2508.21433 (Complexity Trap) | Masking old observations matches LLM summaries at about half the cost. |
| arxiv.org/abs/2510.04618 (ACE) | A full LLM rewrite collapsed the context and accuracy fell below baseline; itemised delta merges fix this. |
| arxiv.org/abs/2507.05257 (MemoryAgentBench) | Overwriting stale facts reached at most 7%. |
| letta.com/blog/benchmarking-ai-agent-memory | A filesystem agent beat Mem0 (vendor benchmark). |
| arxiv.org/abs/2505.16067 | Agents copy retrieved records, so bad memories spread errors. |
| arxiv.org/abs/2507.02554 (AIRA-dojo) | Scoped memory; debug uses the ancestor chain. |
| arxiv.org/abs/2502.13138 (AIDE) | A summarised journal and atomic improvements. |
| arxiv.org/abs/2506.15692 (MLE-STAR) | Ablation finds the most impactful code block to refine. |
| arxiv.org/abs/2405.15793 (SWE-agent) | Concise, bounded tool output helps. |
| arxiv.org/abs/2504.21798 (SWE-smith) | Repetition loops are common in weaker models. |
| arxiv.org/abs/2502.11435 (SMART) | 24% fewer tool calls with better results. |

The full analysis script is in the session scratchpad: `tokens/analyze.py`.

## Status (2026-11-28)

Built and wired: P0 and P1 above. 182 tests pass.

First real runs under the new design, on Titanic:

| Run | Cost | Tool calls | Wasted | Peak context |
|---|---|---|---|---|
| Strategist, old briefs | $0.295 | 11 | 7 | 22k |
| Strategist, new briefs | $0.195 | 2 | 0 | 13.5k |
| Experimenters, old (×4) | $0.044–0.081 | 13 total | 5 | 10–15k |
| Experimenter e0006, new | $0.089 | 3 | 0 | 14k |

e0006 cost a little more because it was the first spawn with the new, larger system prompt, so it paid for one cache write. Later runs read that prefix from cache.

Found live and fixed: the idea-text provenance check normalised plain prose as if it were code and refused 2 legitimate strategist ideas. The shingle check now runs only on code-like parts of an idea (fenced blocks, backtick spans, lines with code syntax). The exact-line paste check still covers all lines.
