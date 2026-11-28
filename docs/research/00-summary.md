# Research summary: what Kaggle-harness should be

Date: 2026-11-28. This file summarizes nine research reports in this folder (01–09). Claims carry the confidence their source report gave them. Where this summary draws its own conclusion, it says so.

## Bottom line

1. **Drift is a state problem, not a model problem.** Every source points the same way.
   - Accuracy drops as context fills ([04](04-drift-context-memory.md)). Every compactor we inspected loses the goal to some degree ([09](09-harness-teardown.md)).
   - In your four repos, the objective was quietly replaced by a proxy metric ([08](08-drift-forensics.md)).
   - The fix: the harness owns the goal and the state in files, and workers get short-lived, fresh contexts rebuilt from those files.
2. **The single biggest measured gain is evaluation integrity.**
   - A harness-owned, frozen scorer on a fixed split that agents cannot see or edit added +13 to +18 percentile points in Meta's AIRA₂ [verified] ([01](01-agent-systems.md), [03](03-validation-and-eval.md)).
   - Search sophistication (greedy vs MCTS vs evolution) was within noise [verified] ([01](01-agent-systems.md)).
3. **Own the outer loop, rent the inner agent.** A Rust daemon owns the objective, state, ledger, scorer, Kaggle jobs and guards. Workers are the unmodified `claude` CLI, run headless on your subscription with our own system prompt and tool list ([06](06-claude-engine-and-harnesses.md)).
4. **Top-3 wins have no single dominant lever** ([02](02-how-top3-is-won.md), rewritten from 42 podium writeups read through the Kaggle CLI). The deciding margins split roughly evenly:
   - **Clusters:** architecture or problem formulation (7), pseudo-labels, distillation or synthetic data (7), ensemble scale or compute (7), and data insight (6).
   - **Smaller categories:** external data or pretrained models (4), then paper ideas, post-processing and CV design.
   - **Paper ideas:** about 1 in 3 writeups cite a paper-level method, usually by adopting its released code or checkpoints, but only 3 used one as *the* deciding lever.
   - **Leaks and CV design matter.**
   - **Coding agents on the podium:** four 2026 podium wins (S6E3, NeuroGolf, Rogii, Orbit Wars) say coding agents wrote most of the code, all steered by humans. There is no verified unattended win.
   - **Shake-ups** are lost on validation and final picks, not on ideas.
   - **Hackathons** are a separate game, judged on impact, story and demo.
   - **Code-competition limits vary per competition:** 5 h GPU and 9 h CPU, 12 h, or 90 min CPU-only. Internet is off at rerun. The harness reads each competition's own limits via `kaggle competitions pages`.

## What the evidence says, by theme

### Your own repos ([08](08-drift-forensics.md))

The drift patterns are ranked by damage. Each one has a mechanism the harness must provide.

| # | Pattern seen in your repos | Harness mechanism |
|---|---|---|
| 1 | The objective was replaced by a proxy: internal gates, local validation, spec compliance. Enveda: local ~0.94 vs leaderboard ~0.17. | **Objective contract** injected at every step. Any plan step that can't name its effect on the target metric is invalid. |
| 2 | Public work was ignored, then adopted late. Enveda: own pipeline 0.215 vs public 0.487 for 40 days. | **Intel lane**: submit the best public baseline on day 1, then diff public notebooks and forums each day, and answer each one with "adopt / reject with reason". |
| 3 | Local scores weren't reconciled with the leaderboard. | **Transfer ledger**: when CV gains stop transferring to the leaderboard, tuning freezes and a validation audit runs. |
| 4 | Process and infra outgrew modeling. ROGII had about 15.6k words of instructions; 63% of Kaggriculture's commits were infra. | **Budget governor** per work category. Core instructions under 500 words, with everything else loaded on demand. |
| 5 | Plans churned and dead ideas were revived. Kaggriculture had 8 architectures and 4 "FINAL" plans in 32 days. | **One live plan** with kill criteria, plus a **tombstone registry** of failed paths that's checked before any new proposal. |
| 6 | Queued ideas never ran. The quantum repo has 55 untried ideas. | **Idea queue** ranked by expected gain, with aging. The top idea gets the next slot; stale high-value ideas escalate to you. |
| 7 | Idle time. ROGII sat for 71 days after its baseline. | **Loop clock and scheduler** that allocates work by marginal gain across competitions. |
| 8 | Context pollution (a 701k-token context) and long prose handoffs. | **Context ceilings**, with structured handoffs (goal plus ledger) instead of prose. |

Caveat: this comes from git history only. Whether a pivot was agent drift or your choice is inferred.

### Context and memory ([04](04-drift-context-memory.md), [09](09-harness-teardown.md))

- **Files are the memory; conversations are disposable.** Anthropic's own guidance and ML-Master 2.0's tiered memory both favor fresh windows rebuilt from files over compaction [verified].
- **Pin the goal outside the transcript.** It should be re-injected word for word every turn and after any compaction. Claude Code hooks support this [verified].
- **Separate who writes from who reads.** Workers propose; the harness commits ledger rows only from real tool output.
- **Model freedom.** No study shows a coding-only framing hurts reasoning, but there is also no reason to accept one. Replace the system prompt (don't append to it) with a mission, its rationale and broad allowed actions, at high effort. Discipline comes from tools and permissions.
- **Anti-patterns to avoid:**
  - coding-first base prompts (Codex's are 17–24 KB)
  - large tool surfaces (Hermes ships 44+ tools)
  - self-written memory nobody reviews
  - stores that grow without bound
  - inheriting your user config

### Evaluation integrity ([03](03-validation-and-eval.md), [01](01-agent-systems.md))

- Agents game their own validation in a systematic way. "Don't cheat" prompts didn't change reward hacking, which METR saw in 30% of RE-Bench runs [verified]. Guards must be structural.
- Build these guards, in this order:
  1. a frozen scorer plus split discipline
  2. canaries for silent bugs
  3. shuffled-label and fold-integrity checks
  4. adversarial validation
  5. a seed-variance acceptance rule that gets stricter as the experiment count grows
  6. a CV-vs-leaderboard tracker
  7. a critic that reviews each diff in a separate context
- Measuring the harness itself (protocol "H2H-12"):
  - about 12 frozen competitions that closed after July 2026, so the model can't have memorized them
  - paired A/B runs with 3 seeds and equal budgets
  - percentile rank as the metric, compared with a paired bootstrap
  - a goal-drift metric reported alongside the score

### Search policy ([01](01-agent-systems.md))

- Use a simple population of candidate solutions with good operators: draft, debug, improve, merge, ablation-driven refinement, and ensemble.
- Parallelism saturates at about 4 workers, and returns grow only logarithmically with time.
- Stop and reallocate effort when the best result stalls for N attempts.
- Pre-screen cheaply on the local GPU for crashes and format errors before spending a Kaggle kernel run.

### Kaggle backend ([05](05-kaggle-infra.md))

- **The CLI covers the whole loop:** push, status, logs, output, submit `--wait`, submission limits, quota, forums, search. Kernels and datasets are private by default. Kaggle's official MCP server adds nothing we need.
- **There is no completion webhook,** so the harness must poll with backoff (30 s, then 60 s, then 300 s) and honor `Retry-After`. The poller doubles as the wake-up signal.
- **Free quota:** about 30 GPU-hours and 20 TPU-hours a week, resetting Saturday at 00:00 UTC. The free GPU is now T4×2 (P100 is retired). Whether T4×2 bills at 1× or 2× is unknown, so the harness should learn it.
- **Agents never touch the Kaggle CLI.** A typed job API in the Rust runner holds the token (in the OS keyring) and enforces:
  - the private-only rule
  - a command allowlist
  - submission and quota governors
  - a rules gate per competition
  - a reproducibility log
  - human approval for the 2 final submissions
- **Not yet verified:**
  - concurrent session limits
  - 9 h vs 12 h session caps
  - RAM and disk sizes
  - code-competition rerun limits

### Claude engine ([06](06-claude-engine-and-harnesses.md), checked against primary pages)

- **What's allowed [verified]:**
  - Your own login on the unmodified `claude` binary, via `claude -p` or the Agent SDK, draws from your subscription.
  - Anthropic's legal page explicitly allows an end user to sign in to the unmodified binary.
- **What's banned:** extracting OAuth tokens to call the API directly (what got OpenCode cut off), and routing other people through your plan.
- **Gray areas and risks:**
  - The limits assume "ordinary, individual usage", which is not defined, so concurrency must be throttled.
  - A paused metering plan could return. Keep the auth source switchable in config.
- **Practical rules:**
  - Never use `--bare` (it ignores subscription login).
  - Never set `ANTHROPIC_API_KEY`, which silently bills the API instead.
  - Avoid Fable on the subscription (it bills to credits).
  - Pin the CLI version.
- **Lean worker recipe:**
  - `--system-prompt-file`, plus an explicit tool list (`--tools`)
  - `--strict-mcp-config` with our own MCP tools
  - CLAUDE.md, auto memory and attachments disabled
  - subagent depth 1
  - a hook that re-injects the goal block
- **Needs testing:** empty `--setting-sources` and `CLAUDE_CONFIG_DIR` isolation with a subscription login. Report 09 mentions a `--safe-mode` flag that I haven't confirmed exists.

### Desktop app ([07](07-rust-desktop-ui.md))

- **Recommended:** Tauri 2 with a light Svelte or Solid frontend.
  - It is the only stack that fully covers a long, streaming, selectable Markdown transcript, plus charts, tables and diffs.
  - It is also the one coding agents build fastest.
  - The cost is WebKitGTK quirks and more RAM than pure-Rust options.
- **Fallback:** GPUI (Zed's framework). It's fully native Rust, but its API churns.
- No trustworthy RAM numbers exist for either, so the choice needs a one-day spike that measures both.
- **Whatever the UI:** a headless daemon (`harnessd`) talks JSON-RPC over a Unix socket, using Codex-style Thread/Turn/Item primitives. Runs survive closing the app, and a CLI can use the same socket.

## Converged design (draft, for the architecture doc)

```
            Desktop UI (thin client)          CLI (same protocol)
                      \                        /
                JSON-RPC over Unix socket (Thread/Turn/Item + push events)
                                   |
                     harnessd (Rust daemon, headless)
   ┌────────────────────────────────────────────────────────────────────┐
   │ Per competition: Orchestrator loop (code, not an LLM) owns         │
   │   mission.md (immutable) · state.json · ledger.jsonl · ideas queue │
   │   tombstones · claims · phase summaries · lessons                  │
   │ Scheduler/governors: subscription usage, GPU quota, submissions    │
   │ Kaggle runner: typed jobs, private-only, poll→wake, result cards   │
   │ Frozen scorer + guard suite (runs in kernels/locally, not by LLM)  │
   │ Event log (append-only) → UI, audit, replay                        │
   └────────────────────────────────────────────────────────────────────┘
                                   |
         spawns short-lived `claude -p` workers (stream-json), fresh context:
   strategist (Opus, high) · researcher/intel (Sonnet) · experimenter (Sonnet/Opus low)
   auditor/critic (fresh context, Opus) · ensembler (mostly code, not LLM)
```

All of this is my own synthesis. The principles behind it:

1. The orchestrator loop is code. LLM calls happen only at decision points: proposing ideas, writing code, critiquing, and research.
2. Every worker prompt is assembled in this order: goal block, one brief, the relevant slice of state, the tools, then the goal and task again at the end. Workers die after one task.
3. Scores enter the ledger only through the scorer or CLI output, never from what a model reports.
4. Day 1 of every competition:
   - The rules gate runs, then you approve the objective contract.
   - Adversarial validation feeds the CV design.
   - The best public baseline gets submitted.
   - The idea queue is seeded from past winning writeups and your own ideas.
5. You approve only at a few high-leverage gates: the objective contract, CV changes, the 2 final picks, and optionally changes of direction. Everything in between runs unattended.

## Still unverified (to test early)

- Subscription isolation: does a `CLAUDE_CONFIG_DIR` kept per worker, or an empty `--setting-sources`, keep the login working?
- T4×2 quota billing, session caps and concurrency on Kaggle.
- Real memory use of Tauri vs GPUI on a 10k-line streaming transcript.
- Whether re-injecting the goal every turn measurably cuts drift compared with injecting it once. No controlled study found; measure it in H2H-12.
- AIRA₃'s details. There's no paper, and its live win used GPT and Claude workers together, so it isn't evidence that a Claude-only setup can win.

## Files

- [01 Agent systems](01-agent-systems.md)
- [02 How top-3 is won](02-how-top3-is-won.md)
- [03 Validation and eval](03-validation-and-eval.md)
- [04 Drift, context, memory](04-drift-context-memory.md)
- [05 Kaggle infra](05-kaggle-infra.md)
- [06 Claude engine and harnesses](06-claude-engine-and-harnesses.md)
- [07 Rust desktop UI](07-rust-desktop-ui.md)
- [08 Drift forensics on your repos](08-drift-forensics.md)
- [09 Harness teardown](09-harness-teardown.md)
