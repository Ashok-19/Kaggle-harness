# 04 - Drift, context engineering, memory systems

Date: 2026-11-28. Tags: **[verified]** = I read the primary source this session; **[unverified]** = snippet, secondary, or self-reported.

## 0. Bottom line

Drift is mostly a harness problem, not a model problem. Models degrade as the context fills, they over-weight early assumptions, and they imitate whatever pattern the context shows. The fix is structural:

1. Keep every worker's context short and rebuilt from files.
2. Keep the goal in a file the harness re-injects. Do not rely on the conversation to carry it.
3. Keep state in structured files that only the harness or a gated writer can change.
4. Verify claims with a fresh-context auditor.
5. Give the model a broad role and room to think, but narrow its tools and its write permissions.

## 1. What causes goal drift

| Cause | Evidence | Meaning for us |
|---|---|---|
| **Context rot** (performance falls as input grows, even on simple tasks) | Chroma tested 18 models, including Claude Opus 4 and Sonnet 4, and held task difficulty fixed while length grew. Topical distractors hurt more as length grew. Models did much better on a ~300-token focused prompt than on the same question inside ~113k tokens of history. Claude models showed the largest gap, mostly from abstaining under ambiguity. **[verified]** https://www.trychroma.com/research/context-rot | Do not run one session for days. Rebuild context per phase. |
| **Context as a finite attention budget** | Anthropic: context is "a finite resource with diminishing marginal returns", and degradation is gradual, not a cliff. **[verified]** https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents | Aim for the smallest set of high-signal tokens. |
| **Lost in the middle** | Accuracy is highest when the relevant information is at the start or end of the context, and drops in the middle. **[verified]** (abstract only) https://arxiv.org/abs/2307.03172 | Goal and current state go at the edges of the prompt, never mid-history. Chroma found needle position did not matter in its tests, so this effect may be weaker in newer models. **[verified]** |
| **Early wrong assumptions** | Across six generation tasks, multi-turn performance averaged 39% worse than single-turn. The cause was mostly unreliability, not lost aptitude. Models make assumptions early, attempt final answers prematurely, and "when LLMs take a wrong turn... they get lost and do not recover." **[verified]** (abstract) https://arxiv.org/abs/2505.06120 | A bad early idea poisons the rest of a long session. Restart from clean state instead of correcting in place. |
| **Goal drift measured directly** | Every evaluated model showed some drift under competing objectives. Drift rises with context length and correlates with more pattern-matching. The best setup (Claude 3.5 Sonnet with scaffolding) held near-perfect adherence past 100k tokens. **[verified]** (abstract) https://arxiv.org/abs/2505.02709 | The scaffold matters as much as the model. |
| **Inherited drift** | Models conditioned on trajectories prefilled by weaker agents often inherit their drift. Instruction-hierarchy adherence is a weak predictor of drift resistance. Prompt wording changes the result. **[verified]** (abstract) https://arxiv.org/abs/2603.03258 | Do not feed a worker the long history of a drifting worker. Hand over only the distilled state. |
| **Pattern imitation** | Manus: repetitive action-observation pairs make agents repeat a pattern, for example across a batch of 20 resumes. They suggest adding controlled variation. **[verified]** (practitioner) https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus | Ten near-identical Kaggle experiment logs in context invite a tenth near-identical experiment. Show a summary, not the raw repetition. |
| **Goal buried under logs** | Manus recites a rewritten `todo.md` near the end of context (about 50 tool calls per task) and says this counters lost-in-the-middle and goal drift. This is a practitioner claim with no ablation. **[verified]** same Manus link | Recitation is cheap. Do it. |
| **Sycophancy** | Five assistants showed sycophancy. Human raters and preference models sometimes preferred convincing sycophantic answers over correct ones. **[verified]** (abstract) https://arxiv.org/abs/2310.13548 | This paper is about agreeing with the user's views, not the latest message in an agent loop. I found no direct study of "latest-message bias" in agents. **[unverified]** inference: the newest tool output and message dominate by recency. Keep user and critic messages out of the worker's rolling context. |
| **Compaction losing intent** | Claude Code's `/compact` replaces the conversation with a structured summary. Project-root CLAUDE.md and auto memory are re-injected from disk. Instructions given only in conversation can disappear. Context that hooks added is summarized away with everything else. **[verified]** https://code.claude.com/docs/en/context-window.md and https://code.claude.com/docs/en/memory.md | Anything that must survive goes on disk and gets re-injected deterministically. |
| **Tool-output flooding** | Tool design guidance: cap output, paginate, and add a `concise`/`detailed` switch. Claude Code caps tool responses at 25,000 tokens by default. Clearing old tool results is the lightest form of compaction. **[verified]** https://www.anthropic.com/engineering/writing-tools-for-agents and the context-engineering post above | Wrap the Kaggle CLI so logs are filtered and summarized before the model sees them. |
| **Narrow system prompts** | See section 5. Direct evidence is thin. | |

Note the date caveat: several of these results come from 2025 models. Newer models are trained for long runs. Anthropic says Fable 5 shows "strong instruction retention across long, complex tasks" and "multiday, goal-directed runs". **[verified]** https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-fable-5 That is vendor-reported, so we should still measure drift ourselves.

## 2. What Anthropic's engineering posts recommend

- **Context engineering** (https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents) **[verified]**
  - Write system prompts at the "right altitude": not brittle if-else rules, not vague guidance.
  - Use XML or Markdown sections.
  - Start minimal on the best model, then add instructions only to fix observed failures.
  - Keep a small tool set with no overlap. If a human cannot say which tool applies, the agent cannot either.
  - Retrieve just in time: keep paths, queries, and links as lightweight identifiers, then load them with tools. A hybrid with some preloaded context is often best.
  - Compaction: maximize recall first, then trim for precision.
  - Structured notes: a NOTES.md or to-do list outside the window.
  - Subagents work in clean windows and return summaries of about 1,000-2,000 tokens.
  - Pick compaction for long back-and-forth, notes for milestone work, multi-agent for parallel research.
- **Long-running harnesses** (https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents) **[verified]**
  - The first session is an initializer. It writes `init.sh`, `claude-progress.txt`, and a first git commit. The initializer and coding agents share the same system prompt, tools, and harness. Only the first user prompt differs.
  - A JSON feature list holds 200+ features, all starting `"passes": false`. Later agents may change only the `passes` field. They chose JSON because models alter it less than Markdown.
  - One feature per session. Commit and update the progress file before ending.
  - Session start routine: `pwd`, read git log and progress file, pick the top unfinished feature, run `init.sh`, run a smoke test.
  - Agents marked features done after only unit tests. End-to-end testing through browser automation fixed much of this.
  - Open question, in their words: whether lessons transfer beyond coding, for example to scientific research.
- **Multi-agent research system** (https://www.anthropic.com/engineering/multi-agent-research-system) **[verified]**
  - An orchestrator saves its plan to external memory so it survives truncation.
  - Each subagent brief states objective, output format, tools, and boundaries. Vague briefs led to duplicated work.
  - Subagents write outputs to storage and pass back references, which avoids a "game of telephone".
  - Extended thinking serves as a planning scratchpad for the lead.
  - Token usage explained about 80% of performance variance on BrowseComp. Multi-agent used about 15x the tokens of chat.
  - A Claude Opus 4 lead with Sonnet 4 subagents beat single-agent Opus 4 by 90.2% on their internal eval. It is a poor fit for work that needs shared context.
- **Agent SDK** (https://claude.com/blog/building-agents-with-the-claude-agent-sdk) **[verified]**
  - Loop: gather context, act, verify.
  - Start with agentic search (grep, tail) before semantic search. Folder structure is a form of context engineering.
  - Verify with rules first, visual checks second, and LLM-as-judge last (called less robust and costly).
- **Writing tools** (https://www.anthropic.com/engineering/writing-tools-for-agents) **[verified]**
  - Build tools around workflows, not raw endpoints.
  - Use a `response_format` enum. The Slack example was 206 tokens detailed versus 72 concise.
  - Return actionable errors with example inputs, and human-readable names instead of UUIDs.
  - Evaluate tools with realistic multi-call tasks and a held-out set.
- **Context editing and memory tool.** Anthropic reports a 39% gain over baseline for memory tool plus context editing, 29% for editing alone, and an 84% token reduction on a 100-turn web search eval. These are self-reported. **[unverified]** (snippet) https://www.anthropic.com/news/context-management
- **Prompting guide for Claude 5-series models** (https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-fable-5 and https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices) **[verified]**
  - Starting a fresh window and reading `progress.txt`, `tests.json`, and git logs can beat compaction, because the latest models are "extremely effective at discovering state from the local filesystem".
  - Use JSON for structured state and free text for progress notes.
  - Audit each progress claim against a tool result from this session. Anthropic says this "nearly eliminated" fabricated status reports in their testing.
  - Separate fresh-context verifier subagents tend to outperform self-critique.
  - Memory: one lesson per file, one-line summary at the top, update rather than duplicate, delete wrong notes.
  - Do not show the model a remaining-token countdown. It can trigger early wrap-up.
  - Older, prescriptive skills can degrade output on the newest models. Re-test them.
  - Do not instruct the model to echo its reasoning as response text. It can trigger a `reasoning_extraction` refusal on Fable 5.

Counterpoint: Cognition argues for single-threaded agents. Its principles are to share full traces, and that actions carry implicit decisions that conflict when run in parallel. **[verified]** https://cognition.com/blog/dont-build-multi-agents Implication: split work by independent artifacts (competition, experiment, research question), not by interdependent edits to the same solution.

## 3. Memory designs and what survives weeks

| Design | Good for | Weak for | Weeks-long fit |
|---|---|---|---|
| **MemGPT / Letta** (OS-style tiers, with the agent paging between a small window and external storage) **[verified]** (abstract) https://arxiv.org/abs/2310.08560 | Chat and documents larger than the window | Agent self-paging adds its own drift risk | Medium |
| **Filesystem as memory** | Letta reports 74.0% on LoCoMo (gpt-4o-mini) using only file tools, against 68.5% for Mem0's graph variant. Vendor-run, one benchmark. **[verified]** https://www.letta.com/blog/benchmarking-ai-agent-memory Manus uses restorable compression: drop page content, keep the URL. | Needs good file conventions | **High** |
| **ML-Master 2.0 HCC** (arXiv 2601.10402, ICML 2026 poster) **[verified]** https://arxiv.org/html/2601.10402 | Kaggle-style MLE over days. L1 holds raw traces for the active phase. L2 holds compact summaries of finished phases. L3 holds cross-task priors from 407 Kaggle competitions. Phase end triggers promotion: raw traces are summarized and removed. | L3 needs a corpus we do not have yet | **High** |
| **Voyager skill library** (executable code skills, retrieved by description) **[verified]** (abstract) https://arxiv.org/abs/2305.16291 | Reusable pipelines (CV folds, TTA, stacking). Skills transferred to new worlds. | Skills can rot. Store tests with them. | High |
| **Reflexion** (verbal lessons stored after failures) **[verified]** (abstract) https://arxiv.org/abs/2303.11366 | Cheap lessons from failed experiments. 91% pass@1 on HumanEval. | Self-generated reflection can be wrong. See section 6. | Medium |
| **AIDE-style tree and ledger** (tree search over solutions) **[verified]** (abstract) https://arxiv.org/abs/2502.13138 | Experiment history as data. Best setup on MLE-bench (o1-preview with AIDE) reached bronze or better on 16.9% of 75 competitions. **[verified]** https://arxiv.org/abs/2410.07095 | Tree lineage is not a strategy | High, as structured data |
| **CLAUDE.md and auto memory** | Instructions are re-injected after compaction. CLAUDE.md should stay under about 200 lines, since longer files cut adherence. Auto memory loads the first 200 lines or 25KB of `MEMORY.md`. **[verified]** https://code.claude.com/docs/en/memory.md | Not task state | High for rules only |
| **Compaction** | Short interactive sessions | Intent loss, as in section 1 | **Low** |

### ML-Master 2.0 ablations

These are most relevant to us. They come from MLE-Bench-Lite, one run per configuration, so they are noisy. **[verified]** https://arxiv.org/html/2601.10402

| Setup | Valid | Above median | Any medal |
|---|---|---|---|
| Full HCC | 95.5% | 81.8% | 72.7% |
| Without L1 | 54.5% | 36.4% | 22.7% |
| Without L2 | 95.5% | 81.8% | 59.1% |
| Without L3 | 95.5% | 72.7% | 54.5% |

On one task, context without HCC passed 200k tokens. With HCC, peak was about 70k. The backbone was DeepSeek-V3.2-Speciale, not Claude, so transfer to our setup is untested. The reported 56.44% medal rate is the authors' own number. **[unverified]** as a replicated result.

**What survives weeks:** files on disk with a defined schema, phase-level promotion from raw to summary, skills with tests, and a lessons store with curation rules. Tiers that depend on the agent remembering to page itself, and compaction, do not.

## 4. Goal anchoring patterns and their evidence

| Pattern | Evidence | Verdict |
|---|---|---|
| **Immutable goal and constraint block re-injected every turn** | Claude Code re-injects project-root CLAUDE.md after compaction **[verified]**. Manus recites its plan at the end of context **[verified]**, but that is a practitioner claim with no ablation. | Do it. It is cheap. Generate it from a file the agent cannot edit. |
| **Structured state file the agent must update** | Anthropic's JSON feature list, where agents may only flip `passes`. They chose JSON because Markdown was more likely to be altered **[verified]**. | Strong. Use a JSON ledger with a schema validator. |
| **Orchestrator owns state, workers get fresh minimal contexts** | Anthropic multi-agent: +90.2% over single-agent on its internal eval, at about 15x tokens **[verified]**. Cognition warns of conflicting decisions between parallel workers **[verified]**. | Strong for independent subtasks. Costly in tokens, which matter for a subscription quota. |
| **Fresh start over compaction** | Anthropic's prompting guide recommends considering it **[verified]**. | Strong. |
| **Checkpoints and acceptance criteria** | Tests defined up front, and end-to-end checks beat unit-level checks **[verified]**. | Strong. For Kaggle, the acceptance test is a local CV score, a submission-format check, and a leaderboard probe. |
| **Critic or auditor against the goal** | Anthropic: fresh-context verifiers "tend to outperform self-critique" **[verified]**, and the claim-audit prompt "nearly eliminated" fabricated status reports in their testing **[verified]**. Both are vendor-reported. Independent work finds LLMs struggle to self-correct reasoning without external feedback **[verified]** (abstract) https://arxiv.org/abs/2310.01798 | Use a fresh-context auditor with access to artifacts, not just to the worker's narrative. |
| **Keep errors in context** | Manus **[verified]** | Keep failures in the ledger so they are not repeated. |

I found no controlled study that isolates the effect of "goal reminder every N turns" for a modern Claude model. That is a gap, and a cheap one to test with our own runs.

## 5. Model freedom

The evidence on personas is mixed, and most of it measures factual accuracy rather than creativity.

- Zheng et al. tested 162 personas on 2,410 factual questions. Personas did not improve accuracy, and the effect of each persona was "largely random". **[verified]** (abstract) https://arxiv.org/abs/2311.10054
- The Wharton "Playing Pretend" report found expert personas gave no consistent accuracy benefit across six models. Domain-mismatched experts sometimes hurt, and low-knowledge personas often reduced accuracy. The authors say personas may still help with context, perspective, and tone. **[unverified]** (search snippets) https://gail.wharton.upenn.edu/research-and-insights/playing-pretend-expert-personas/ A dissenting preprint claims the opposite. I did not read it. **[unverified]** https://arxiv.org/pdf/2603.20225
- Anthropic's docs say a one-sentence role "focuses Claude's behavior and tone". **[verified]** https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices
- Anthropic says to state the reason behind a request, because context lets the model connect the task to relevant knowledge. **[verified]** (Fable 5 guide)
- On effort, Anthropic says to use `high` by default and `xhigh` for the most capability-sensitive work. They also say higher effort "often produces excellent verification behavior". Lower effort can still beat older models at their highest. **[verified]** (Fable 5 guide)
- I found **no study** showing that a coding-only system prompt hurts reasoning or creativity. That is a hypothesis from the user's experience. Treat it as plausible, not proven, and test it.

Practical reading: a "Kaggle Grandmaster" persona will not by itself add knowledge. What helps is a mission statement with its reason, success criteria, and permission to do non-coding work (read papers, study the data, design validation, question the plan). Tool discipline comes from the tools and from permissions the harness enforces, not from a narrow persona.

Proposed framing for every worker:
1. Mission: "Win this competition (target top 3). Here is why, here is the metric, here is the deadline."
2. A role line about the discipline, such as "You are a research scientist and competitor who treats experiments as evidence". Keep it short.
3. Explicit license to read, think, and propose non-coding actions, written as an allowed-actions list.
4. Hard boundaries stated as rules the harness also enforces (no vendors other than Claude, no extra spend, submission limits).
5. Effort `high` by default, `xhigh` for planning and strategy turns, lower for routine log reading.

## 6. Hallucination reduction

- **Allow "I don't know"**, extract quotes before analyzing, and require a supporting quote per claim, retracting any claim without one. **[verified]** https://platform.claude.com/docs/en/test-and-evaluate/strengthen-guardrails/reduce-hallucinations
- **Audit claims against tool results.** See the Fable 5 guide above. **[verified]**
- **Chain-of-Verification**: draft, generate verification questions, answer them independently, then revise. Reduces hallucination in the paper's tests. **[verified]** (abstract) https://arxiv.org/abs/2309.11495
- **Self-correction without outside feedback is unreliable.** **[verified]** (abstract) https://arxiv.org/abs/2310.01798 Give the verifier something external: a script, a CV run, or a source document.
- **Model difference.** In Chroma's distractor tests, Claude models hallucinated least and often abstained. **[verified]** Abstaining is a risk too, since it cost Claude accuracy on long conversational prompts.
- **Tool design.** Return human-readable names instead of IDs, which Anthropic says reduced hallucinations (no figure given). **[verified]**

For Kaggle specifically:

- Every claim in research notes carries a source URL and a verbatim quote, or the tag "unverified".
- Observations (a CV score from run `exp-042`) and inferences ("feature X helps") sit in separate fields.
- No claim of improvement without a ledger entry containing a run ID, a CV score, and the code commit.
- Leaderboard numbers come from the Kaggle CLI output, copied by code, not typed by the model.

## Implications for Kaggle-harness

### Principles

1. **Files are the memory. Conversations are disposable.** Any worker session can be killed and rebuilt from files.
2. **The harness, not the model, owns the goal.** The goal block is generated from `mission.md` and cannot be edited by workers.
3. **Separate who writes from who reads.** Workers propose. The orchestrator commits to the ledger after the auditor passes.
4. **Small windows.** Target well under 100k tokens per worker session. ML-Master's peak of about 70k is a useful reference (different model, so only a loose benchmark).

### Layout (per competition)

```
comp/<slug>/
  mission.md        # IMMUTABLE. Goal, metric, deadline, rules, constraints, why. Human-edited only.
  state.json        # Orchestrator-owned. Phase, current hypothesis queue, budget used (CLI calls, GPU hours), submissions left.
  ledger.jsonl      # Append-only experiments: id, parent id, hypothesis, commit, kernel ref, CV score, LB score, status, artifact paths.
  claims.jsonl      # Facts and inferences with source URL or ledger id, kind (observation/inference), verified flag.
  lessons/          # One lesson per file, one-line summary on top (L2-style). Curated by the orchestrator.
  phases/           # Phase summaries (L2). Written when a phase ends. Raw logs are then archived.
  raw/              # Kernel logs, outputs (L1). Never loaded whole. Accessed through a filtered tool.
  checkpoints.json  # Acceptance criteria per phase, in the JSON "passes" style.
global/
  skills/           # Voyager-style tested code (CV splits, stacking, TTA). Retrieved by description.
  priors/           # Cross-competition lessons (L3). Starts empty. Fill it from the user's past work and from our own runs.
```

### Who reads and writes

| Actor | Reads | Writes | Context lifetime |
|---|---|---|---|
| **Orchestrator** (one per competition) | `mission.md`, `state.json`, ledger summary, phase summaries, lessons index | `state.json`, accepts ledger and lesson writes | Rebuilt at each phase boundary or when it reaches ~60% of target size. Restart from files, not compaction. |
| **Researcher worker** | Mission block, one question brief, allowed sources | A findings file with source URL and quote per claim | One question. Dies after returning a 1-2k token summary and a file path. |
| **Experiment worker** | Mission block, one hypothesis brief, parent experiment's code and result summary, relevant skills | Code, a proposed ledger entry, a kernel run via a wrapped CLI | One experiment. |
| **Auditor** (fresh context) | Mission block, the worker's output files, ledger rows, raw artifacts it asks for. Not the worker's narrative. | Pass/fail with reasons and evidence IDs | One audit. |
| **Critic/strategist** (periodic, `xhigh` effort) | Mission, ledger table, phase summaries | A drift report: "Are we still pursuing the top-3 objective? What assumptions have gone unchallenged?" | One run per phase or per N experiments. |
| **Harness code** (not an LLM) | CLI output | Ledger rows with scores copied from CLI output, tool-output filtering, goal-block injection | Persistent |

### When contexts are rebuilt

- Every worker starts from a template: mission block (top), brief, relevant state slice, then tools. The state summary and current task are repeated at the end of the prompt, to guard against lost-in-the-middle.
- Orchestrator rebuild triggers: phase boundary, ~60% of target size, a failed audit, or a ledger-level surprise (for example, a large LB/CV gap).
- Compaction is the fallback only, with a SessionStart-style hook that re-injects the mission block. The Claude Code docs show this is supported **[verified]**.
- Never show a remaining-token count to the model.

### Anti-drift mechanisms

1. **Goal block** (mission, metric, constraints, current phase, next acceptance criterion) is generated from files and injected into every worker prompt and at every turn of the orchestrator.
2. **Gated writes**: `mission.md` is read-only to agents. The ledger accepts only rows that cite a run ID. Claim rows need a source or `unverified`.
3. **Drift check**: each phase ends with the auditor and critic. They answer in a fixed format: current objective as understood, evidence for progress, evidence against, proposed next step.
4. **Tool output discipline**: a wrapper around the Kaggle CLI returns `concise` by default (last N log lines, errors, metrics), with `detailed` by explicit request and pagination. Raw logs stay in `raw/`.
5. **Observation vs inference** are separate fields everywhere.
6. **Cross-competition scheduler** (2-3 comps at once): each competition has isolated state directories. A shared quota and rate limiter sits above them, because the subscription budget is shared and multi-agent runs cost far more tokens (Anthropic reports about 15x chat for multi-agent). **[verified]** (multi-agent post)

### Open questions to test early (cheap)

- Does re-injecting the goal block every turn measurably cut off-topic actions, compared with injecting it once at the start? No controlled evidence found.
- Does a broad "research scientist" mission prompt change idea quality versus a coding-assistant prompt? Run an A/B on 10 ideation prompts, judged blind.
- Does a fresh-restart-from-files policy lose anything compared with long sessions? Track repeated experiments in the ledger.
- Is a quota budget for the auditor and critic worth it? Measure the fraction of audits that find a real problem.

### Could not verify

- Latest-message sycophancy in agent loops: no direct study found.
- Any controlled evidence that narrow coding-only system prompts hurt reasoning or creativity.
- The Wharton persona report beyond search snippets, and the dissenting arXiv 2603.20225 paper.
- AIDE's internal memory and summarization details (abstract only).
- Anthropic's 39% / 84% context-editing figures (snippets only).
- ML-Master 2.0's results beyond the author's own tables, and whether HCC transfers to Claude.
