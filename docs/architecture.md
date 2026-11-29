# Kaggle-harness architecture (draft v0.3)

Status: draft for review, 2026-11-28. Evidence: [docs/research/00-summary.md](research/00-summary.md). v0.2 applied an independent design review (§19); v0.3 makes ML research a first-class lane (§5.4) and routes Kaggle lookups through the CLI.

## 1. Purpose

Win Kaggle competitions (target: top-3) by letting Claude work autonomously for weeks without drifting from the real objective. It runs 2–3 competitions at once on the user's existing Claude subscription and free Kaggle compute.

The harness must be excellent at **ML research**, the core of winning. That means:
- reading the literature and past winning solutions
- forming hypotheses
- designing experiments and ablations
- reproducing methods
- recording negative results honestly

Research is a first-class lane (§5.4), not an add-on.

Non-goals:
- A general coding assistant.
- Multi-user or hosted use.
- Other model vendors.
- Paid compute.
- Feature bloat.

## 2. Decisions so far

| Decision | Choice | Source |
|---|---|---|
| Model access | Unmodified `claude` CLI, headless (`claude -p`, stream-json), on the user's own subscription login. Never `--bare`, never `ANTHROPIC_API_KEY`. | Research [06], checked against Anthropic's legal and support pages |
| Compute | Kaggle kernels via the Kaggle CLI, **CPU kernels by default**, GPU/TPU rationed. Local machine only for lint/syntax checks and small scoring; minimal local storage. | User; review |
| Core | One Rust binary, `harnessd` (daemon + `mcp` subcommand + CLI). The orchestrator loop is code, not an LLM. | Research [01][04][06]; review |
| UI | Native Rust, GPU-rendered desktop client modelled on the Claude Code desktop app (§14), milestone 2. No web view. | User (2026-11-28, replaces Tauri 2 + Svelte) |
| Git | Every competition is linked to the user's private GitHub repo. Only the harness commits, on its own `harness` branch under `hk/`: one commit per experiment, tags for champions, LB probes and finals; no data, predictions, holdout or secrets (scanner); pushes hourly and on key events, after a privacy and fast-forward check ([m1-s3.md](m1-s3.md)). | User (2026-11-28) |
| LB probes | Automatic within the daily cap minus a reserve; the 2 finals always need the user. | User (2026-11-28) |
| Away from keyboard | Slack bot: alerts, daily digest, 👍/👎 reactions approve or reject gates (the code accepts only these two), text and `/hk` commands; only the user's Slack id is obeyed. Non-urgent posts are held while the app is in use (`notify.away_only`, G47). | User (2026-11-28) |
| Local compute | Hard limits on every worker, enforced by cgroups and a watchdog, with user-defined time-of-day profiles (§9.1). Never a prompt rule. | User (2026-11-28) |
| Human gates | Objective contract, CV-scheme changes, the 2 final submissions. Direction changes notify the user and go ahead unless vetoed within a timeout. | User |
| Milestone 1 | The core loop + CLI, proven on one competition chosen for compute feasibility. | User; review |
| Hackathons | Milestone 2; the core must not block it. | User |
| Search | A population of solutions with good operators; no MCTS. | Research [01] |
| Biggest lever | A consistent, harness-computed score on a fixed split that agents can't edit, checked against the leaderboard. | Research [01][03]; review |

## 3. System overview

```
 hk CLI (M1)                     Desktop app (native Rust, M2)
     \                                   /
      core API (Rust library) ── M2: JSON-RPC over Unix socket
                          |
 ┌──────────────────── harnessd (Rust, tokio) ─────────────────────┐
 │ orchestrator (per competition): phases + step cycle             │
 │ scheduler  : concurrency caps, sleep-on-limit, loop clock       │
 │ engine     : spawns/streams `claude -p` workers, builds context │
 │ kjobs      : typed Kaggle job runner; poller = wake-up source   │
 │ scoring    : harness-appended score cell + local re-scoring     │
 │ store      : JSONL files (truth) + one SQLite index             │
 └─────────────────────────────────────────────────────────────────┘
        | `harnessd mcp` (stdio, per worker)   | kaggle CLI (token from keyring)
   the ONLY way workers read/write state       private kernels/datasets, submissions
        |
  claude -p workers (fresh context per task; same session resumed only to debug)
```

Three properties are non-negotiable:
1. The harness, not the worker, holds the goal and re-injects it.
2. Workers propose; the harness validates and commits.
3. Workers never touch the Kaggle CLI, the token, the submissions or the scoring code.

## 4. Competition workspace

```
~/.local/share/kaggle-harness/comps/<slug>/
  mission.md       # Objective contract. Human-approved; immutable to agents.
  rules.json       # Extracted rules. Human-approved; re-checked daily.
  plan.json        # THE single live plan: current bet, champion family, kill criterion, review date.
  state.json       # Orchestrator-owned: phase, budgets, champion, frontier, open gates.
  split/           # Fold + holdout id lists (hash-pinned).
  ledger.jsonl     # Append-only experiments; scores written only by harness scoring / CLI output.
  ideas.jsonl      # Idea queue (user ideas flagged, reserved share).
  tombstones.jsonl # Falsified paths + evidence; enforced server-side.
  intel/           # Public notebook/forum digests; each item answered adopt/reject.
  research/        # papers.jsonl (paper → method → claimed gain → applicability), notes/ (one
                   # question per note), claims.jsonl (observation vs inference, source or evidence id).
  phases/          # One structured summary per finished phase.
  events.jsonl     # Append-only event log (audit, replay, later the UI).
  raw/             # Bounded log tails. Never loaded whole.
  work/            # The only agent-visible directory (one fixed path per competition).
```

**Truth and indexing.** The JSONL files are the source of truth, and one SQLite file indexes them for queries.

**Storage limits.**
- Each workspace has a size cap. The default is 2 GB.
- Prediction files are not downloaded by default.
- Artifacts stay on Kaggle: as kernel outputs chained with `kernel_sources`, or as private datasets.

**Cross-competition memory** (`global/priors`, `global/skills`) comes in M2.

### 4.1 The objective contract (`mission.md`)

The contract is generated at onboarding and approved by the user. Its fields:
- competition, metric and direction
- **scorer type**: `holdout` | `lb_only` | `simulator` | `exact_objective`
- target (top-3)
- the **frontier**: the top-3 leaderboard score and the best public-notebook score, refreshed daily by the harness
- deadline and key dates
- final-submission rules and the daily submission cap
- compute limits (code competition? internet?)
- allowed external data and models
- the definition of progress (§8.3)
- an explicit out-of-scope list

The user's ideas don't live here. They go to the idea queue (§5.5).

### 4.2 The single live plan (`plan.json`)

It holds four things:
- the current bet, in one paragraph
- the champion family
- the kill criterion, as a measurable condition and date
- the next review point

The plan can change only through a **plan diff**:
- It states what changes, the expected gain over the champion, and the evidence.
- The harness logs it and notifies the user.
- The user can veto it within a timeout (default 6 h).
- Without such a diff, nobody can switch architectures or strategy, including the strategist.

This gives one live plan, with kill criteria in place of repeated "FINAL" plans.

## 5. Orchestrator

### 5.1 Phases

**0. Feasibility** (runs before anything else, while the user is choosing a competition):
- Estimate the compute the competition needs against the free quota: CPU-feasible, GPU-hours, TPU, code-competition runtime.
- Recommend go or no-go.
- If it's GPU-heavy, say plainly whether top-3 is realistic on the free quota.

**1. Onboard:**
1. Fetch the rules into `rules.json`. This is a user gate.
2. Run an **EDA kernel**. EDA always runs on Kaggle, so local machine size doesn't matter. It covers:
   - train/test shift and adversarial validation
   - duplicates
   - ID and time structure
   - label generation
3. A strategist proposes the CV scheme. The **holdout is built to mimic the measured shift**, not just a random split. This is a user gate.
4. Retrieve past winning writeups from similar competitions to seed the idea queue.
5. Draft the contract and the first plan. This is a user gate.

**2. Baseline:**
- Read the best public notebook's LB from the kernel list as the public floor (an alarm, never a target; see [m1-s3.md](m1-s3.md) "Public work and local optima"). In deterministic competitions (`EnsembleAllowed`), public solutions are re-scored and banked per task instead.
- Build a harness baseline.
- Record the first CV/LB transfer point.

**3. Explore:**
- The step cycle (§5.2) runs over the idea queue.
- The intel lane runs daily.

**4. Exploit:**
- Narrow to the champion family.
- Find the data lever: pseudo-labels, distillation, external data, TTA.
- Run multi-seed fits.

**5. Ensemble** (fully in M2):
- Mechanical, over banked candidates: hill climbing, stacking, rank blends.
- A nested check guards against overfit.

**6. Endgame** (fully in M2):
- Shake-up analysis.
- Refit on all labels.
- Pick 2 diverse finals using CV mean and variance, as a user gate.
- Write the reproducibility record.

Phase advance needs the criteria in `state.json` and **leaderboard confirmation** of the current champion family.

### 5.2 The step cycle (one experiment)

```
scheduler picks idea (reserved share for user ideas; tombstone gate already passed)
  → experimenter worker (fresh context: goal block + plan + brief + parent result card)
  → writes code in work/<exp>/ against the kit (or a foreign notebook as-is)
  → local lint/syntax + leakage lint (no direct /kaggle/input/<comp> reads outside the kit)
  → smoke run: CPU kernel on a subsample (doesn't use GPU quota)
  → full run: CPU or GPU kernel (quota reserved), score cell appended by the harness
  → on failure: resume the SAME experimenter session to debug (until context ceiling)
  → result card: score, prediction hash, runtime, failure class, log tail, "observations/surprises"
  → auditor (Sonnet; Opus for champion candidates and flagged runs; fresh context)
  → harness commits ledger row; banks the candidate if gain ≥ 0; promotes champion only if it
    passes the acceptance rule; observations become ideas; failures become tombstones
  → wake strategist on: new champion, failed audit, transfer break, N stalls, plan review date
```

**Concurrency.** It's sized from the job slots available: about 2 GPU slots and several CPU slots in total, shared across all competitions. It is not sized from research saturation curves. Extra work waits in the queue.

### 5.3 Roles

| Role | Model / effort | Tools | Lifetime |
|---|---|---|---|
| strategist | opus / high | hk-mcp (read, propose, plan diff), web search/fetch, **analysis kernel jobs** (Python on data, via kjobs) | one decision |
| experimenter | sonnet / medium (opus / medium for hard tasks, per config) | Read/Edit/Write/Bash in `work/` (sandboxed), hk-mcp | one experiment + its debug loop |
| auditor | sonnet / medium; opus / medium for champions and flags | Read (`work/` + result artifacts), hk-mcp read | one audit; per-phase drift review |
| intel | sonnet / medium | hk-mcp (`kaggle_read`, `intel_record`), web search/fetch | one daily sweep |
| researcher | sonnet / medium for gathering; opus / medium for synthesis and method design | hk-mcp (`paper_search`, `paper_read`, `kaggle_read`, `research_record`, `analysis_run`), web search/fetch | one research question |

The strategist runs at onboarding, at phase boundaries, on wake triggers, and in **diverge mode** every N experiments. In diverge mode it must propose ideas from *outside* the champion family.

The auditor's per-phase drift review answers a fixed set of headings:
- the objective as it currently understands it
- evidence for progress, and evidence against
- the modeling-work share
- assumptions nobody has challenged
- the next step

### 5.4 Research lane (first-class)

The research lane turns literature and past solutions into tested hypotheses. It runs from onboarding to the end.

**1. Priors at onboarding.**
- The researcher pulls winning writeups for similar past competitions through the Kaggle CLI: `competitions topics list/show`, `search -t discussion`.
- It also uses the harness's priors library of recurring winning techniques by domain, which comes from research report 02.
- Out of these come the first ideas, each with a source attached.

**2. Literature review per open question.**
- The strategist asks questions such as "best known methods for X under shift Y".
- The researcher searches papers (arXiv API, Hugging Face papers, Papers with Code mirrors), GitHub implementations and Kaggle discussions.
- Results are recorded in `research/papers.jsonl`. Each entry records:
  - the method
  - the claimed gain and its setting
  - the evidence strength
  - whether it fits this competition: data, metric, compute, rules
- Paper fetching runs on the harness side and returns bounded sections, so a 40-page PDF never floods a worker's context.

**3. From method to hypothesis.**
- An adopted method becomes an idea that states:
  - the expected effect
  - the mechanism, meaning why it should work here
  - a pre-registered test
  - its ablation plan
- An idea without a stated mechanism is rejected at `idea_propose`.

**4. Reproduction first.**
- Before stacking a borrowed method onto the champion, run a minimal reproduction of it against the current baseline.
- A failed reproduction becomes a tombstone that carries the paper reference.

**5. Ablations and negative results.**
- Every champion promotion records which components carry the gain, via a leave-one-out ablation when it fits the compute.
- Negative results are written up as tombstones with the reason. They count as research output, not as waste.

**6. Research memory.**
- Claims separate observation from inference, and every claim cites a paper, a writeup or a ledger id.
- Workers are briefed from the notes, never from raw papers.
- At competition end, the researcher distills cross-competition lessons into `global/priors/`. That's M2, with user approval.

**Budget.** The research lane has a reserved share of worker slots, kept from being crowded out by experiments.
- default: about 20%
- higher during Onboard and early Explore
- lower during Endgame

### 5.5 Your ideas

- **Adding an idea.** `hk idea "<text>"` (and a box in the M2 app) adds it to the queue, flagged `user`.
- **Reserved slots.** User ideas get a reserved share of experiment slots, 1 in 4 by default.
- **Pre-registered test.** Each one becomes a hypothesis with a test registered up front.
- **Deadline.** Each one must either run within K hours (default 48) or be rejected by the auditor with evidence. The rejection is shown to you.
- **No silent re-ranking.** Model-written gain estimates can't push user ideas down indefinitely. The aging rule escalates stale ones to you.

## 6. Workers and context

### 6.1 Prompt assembly

The system prompt replaces Claude Code's default completely.

1. **System prompt** (cache-stable, under 500 words per role):
   - The mission framing: an expert Kaggle Grandmaster and research scientist who must win this competition. All domains are in scope.
   - Evidence rules: separate observation from inference, cite evidence ids, never invent results.
   - Tool discipline, and the role.
2. **Stable competition context** (cache-stable within a phase): a contract digest and the plan.
3. **Goal block** (volatile, so it goes after the cacheable prefix): champion score, frontier, gap, phase, budgets left, and the next acceptance criterion.
4. **One brief**: the task, input references, the output schema, and the stopping rule.
5. **State slice**: the parent result card, related tombstones, relevant intel.
6. **Closing restatement** of the goal and task.

**Re-injection.** A `UserPromptSubmit` and `PostToolUse` hook appends a one-line goal reminder. If a session ever compacts, a `SessionStart` hook re-injects the full goal block.

**Context ceiling.** Below about 100k tokens. Past that, the worker restarts from files.

**Tool output.** `hk-mcp` outputs are concise by default and paged.

**Caching.** All workers of a competition run in one fixed working directory (`work/`), so cache prefixes stay warm.

### 6.2 Claude invocation (per worker)

```
claude -p --input-format stream-json --output-format stream-json --verbose
  --model <role.model> --effort <role.effort>
  --system-prompt-file <generated>.md
  --tools "<role.tools>"
  --setting-sources "<none or project, per M0-1 result>"
  --strict-mcp-config --mcp-config <harnessd-mcp.json>
  --settings <generated: sandbox on, deny rules, our hooks only, no memory>
  --max-turns <role.cap> --session-id <uuid>   (--resume <id> only for the debug loop)
env: ANTHROPIC_API_KEY unset · CLAUDE_CODE_DISABLE_CLAUDE_MDS=1 · CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
     CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH=1 · DISABLE_AUTOUPDATER=1 · CLI version pinned
```

**M0 results:**
- This shape works on the subscription (`apiKeySource: none`), with about 1k tokens of base context.
- Our `--settings` hooks apply under `--setting-sources ""`.
- Don't use `--safe-mode`: it drops our hooks.
- `rate_limit_event` reports five-hour and seven-day utilization, which feeds the governor.

**Fail closed.** If the `system/init` event lists any hook, plugin, MCP server or tool the harness didn't configure, the worker is killed and an alert is raised. Built-in plugins, bundled skills and built-in agents are allow-listed, since they're inert without the Skill and Agent tools. Example: the user's global RTK Bash-rewrite hook leaking in.

**Usage.** It's read from `result` events. Rate-limit and usage-limit events drive the scheduler (§11).

## 7. `harnessd mcp`: the workers' interface

This is a subcommand of the same binary. It's launched per worker with that worker's role and competition fixed. Every call is authorized by role and forwarded to the daemon.

| Tool | Purpose |
|---|---|
| `goal_show`, `plan_show` | Read-only goal block and live plan. |
| `ledger_query`, `result_card` | Paged ledger rows; one experiment's card. |
| `ideas_list`, `idea_propose` | Propose an idea. **Server-side** tombstone/equivalence check: rejected proposals return the evidence. |
| `plan_diff_propose` | Strategist only: proposes a plan change (§4.2). |
| `experiment_submit` | Hand a finished `work/<exp>/` to the harness (lint → smoke → run). |
| `analysis_run` | Strategist/intel: run a short Python analysis on competition data as a CPU kernel; returns concise output. |
| `job_status` | Own jobs, concise. |
| `kaggle_read`, `intel_record` | Read public notebooks (via `kernels pull`, diffed by the harness), discussions, rules pages and writeups. Read-only Kaggle CLI, run by the harness: `competitions pages --content`, `competitions topics list/show`, `search`, `leaderboard`. Record adopt/reject with reason. |
| `paper_search`, `paper_read` | Search papers (arXiv API, HF papers) and read bounded sections (abstract, method, results, specific section) fetched harness-side. |
| `research_record` | Record a paper entry, research note or claim (observation vs inference, source required). |
| `verdict_submit` | Auditor verdicts in a fixed schema. |

There's no tool to edit the mission, scores, split, rules or submissions.

## 8. Evaluation integrity

### 8.1 The kit

`hk-kit` is a small, versioned Python package. It's stored once per version as a private Kaggle dataset, pinned by hash. Experiment code implements:

```
fit(train, unlabeled)   # unlabeled = test + holdout features (enables pseudo-labels, TTA, transductive)
predict(features)       # predictions for holdout ids and test ids
```

It also provides helpers for multi-stage pipelines.

The kit owns:
- loading, which **drops the holdout labels before agent code runs**
- fold assignment from `split/`
- seeding
- the metric implementation
- output conventions

**Scorer types other than `holdout`:**
- `lb_only` competitions score through rationed leaderboard probes.
- `simulator` and `exact_objective` competitions (agent or simulation tasks, optimization tasks) use a harness-owned evaluation script, frozen and hash-pinned, in place of the holdout metric.

**Foreign jobs** (deterministic competitions only) run public solutions unchanged so the pinned evaluator can re-score them. Under `IdeasOnly`, public notebooks are read for ideas only and their code and outputs are refused as inputs.

### 8.2 How scores are computed (soft-hide threat model)

Full secrecy isn't possible on Kaggle. Any kernel that mounts the competition source can see `train.csv` with its labels. The aim is **consistency and tamper-evidence**, which is where AIRA's measured gain came from. It works like this:

1. The kit loader drops the holdout labels. A leakage lint rejects code that reads competition files outside the kit.
2. The harness appends a **score cell** after the agent code. It computes the holdout score inside the kernel and emits only the score plus a hash of the predictions.
3. **Spot checks.** For a sample of runs, and for every champion candidate, the harness downloads the small prediction file and re-scores it locally. A mismatch means a failed audit and a tombstone.
4. The auditor reviews each diff for any path to the labels.

### 8.3 What counts as progress (anti-proxy rule)

- **Banking.** Any candidate with a non-negative holdout gain is banked into the candidate pool. That keeps small wins for the ensemble.
- **Champion promotion** needs both:
  - the acceptance rule: repeated CV or seeds, a paired bootstrap, and a minimum effect size
  - and **LB confirmation for each new champion family**. One submission probe checks that the gain transfers.
- **Transfer tracker.** It tracks the CV-to-LB ratio across probes. When transfer breaks, tuning freezes. The auditor then runs a validation review, and changing the CV is a user gate.
- **The gap to the frontier** (the top-3 leaderboard score) is always in the goal block. A strong local score with a big leaderboard gap counts as an alarm, not as success.

### 8.4 Guards (in M1)

| Guard | When |
|---|---|
| Hash check of the kit, split and score cell | Every run |
| Canaries; format, ID and NaN checks against the sample submission | Every run |
| Shuffled-label run and fold-integrity check | Every new pipeline family |
| Leakage lint and the auditor's diff review | Every run |
| Transfer tracker plus an LB probe per champion family | Every champion |

Deferred to M2:
- adversarial validation as a recurring guard (in M1 it's part of onboarding EDA)
- the provenance scan
- a tightening threshold as the experiment count grows

## 9. Sandboxing and permissions

M0 finding ([spikes](spikes/m0-results.md)): Claude Code's built-in sandbox fails closed on Ubuntu 24.04, because AppArmor restricts nested user namespaces. A harness-level bubblewrap jail around the whole worker process works.

**Experimenters:**
- Each worker runs inside a **harness-owned bubblewrap jail**:
  - root filesystem read-only
  - `tmpfs` over the harness data dir, `~/.kaggle` and `split/`
  - `work/<exp>/` and `~/.claude` writable
- Claude Code's own sandbox stays off.
- Writes are allowed only in `work/<exp>/`.
- **Explicit permission `deny` rules for Read, Edit and Write** on the harness data dir, `~/.kaggle`, `~/.claude` credentials and `split/`. The sandbox covers Bash only, so these rules are needed.
- Network is limited by config.

**Other roles:**
- No Bash.
- Data analysis goes through `analysis_run` kernels.

**Permission mode:** `dontAsk` with explicit allow lists. Anything unlisted is denied.

### 9.1 Local compute limits

Earlier harnesses got local limits as prompt rules. The agents followed them for a day or two and then used the whole machine. Here a limit is something the kernel enforces, which the agent cannot change:

- **Local is light** ([adaptive-compute.md](adaptive-compute.md) Part A). Heavy CPU work runs in Kaggle CPU kernels, never on the laptop:
  - Exact-objective verification, public-artifact ingestion and re-verification always run in Kaggle CPU kernels (4 verifier workers; up to `verify_lanes` = 2 at once within the session governor). `run_tool` refuses `verify`, `extract` and `train` before anything is spawned.
  - Local helper jobs declare a class (`Ast`, `Hash`, `Assemble`, `Analysis`) with a wall-clock, CPU-seconds, 1-core and RAM budget (`limits.json` → `local`), enforced by a helper scope (`RuntimeMaxSec`, `CPUQuota`, `MemoryMax`) and `prlimit --cpu`. A helper killed over budget is an error naming the budget and the Kaggle route (`local_budget_exceeded`). Every `python3` spawn goes through `limits::job_command` (a safety test checks the sources).
  - Workers: the Bash tool's timeouts are pinned in the worker settings (2 min default, 5 min max); the watchdog kills the worker's non-claude processes once they pass 600 CPU-seconds in a run, background jobs included; the PreToolUse hook refuses `run_local.py --mode full`/`--full` and `--workers` above 1, and `run_local.py` itself refuses them.
  - Downloads go through one gate (`kjobs::local_download`): per-kind caps (artifact 100 MB, kernel output 50 MB, mirror 200 MB), free disk ≥ max(10 GB, 10 %) after the download, the harness home ≤ 5 GB (retention evicts re-fetchable non-champion artifacts first), and the kaggle CLI runs under `prlimit --fsize`. The mirror keeps only the evaluator's marker dirs and the simulator. A refused download says why and points at attaching the data to a kernel.
  - A one-time, idempotent migration at serve start empties `desktop_tasks` and points bank rows held only locally back at the Kaggle kernels they came from (`local_is_light_migration` event).
- **The harness slice.** Every worker and helper scope runs in one user slice, `hk.slice` (`hkx-<instance>.slice` for a test instance). The active profile caps **the whole harness** there (`MemoryMax`, `CPUQuota`), with `CPUWeight=idle`; each scope also keeps the profile as its own cap, so a lone worker can use it all.
- **Scope.** Every worker (`claude` and every process it starts) runs in a transient systemd user scope with cgroup v2 limits: a CPU quota, a memory cap with swap off, a task cap, CPU weight 20, and `OOMPolicy=continue` (a python child's OOM kills only that child, not claude). `choom -n 1000` gives everything in the jail `oom_score_adj=1000`, so a global OOM takes harness work before the user's apps. There is no per-scope `MemoryHigh` (with swap off it stalls a growing process in D state instead of letting the OOM killer act) and no `ionice` (the io controller is not delegated here).
- **Adaptive layer** ([adaptive-compute.md](adaptive-compute.md) Part B, `adaptive.rs`, `pressure.rs`). While local work runs, a sampler reads the user's own pressure every 2 s (MemAvailable, the session scopes' and app.slice's PSI, non-harness CPU) and parks when the harness is idle. CPU pressure lowers the slice's quota (never kills); memory pressure holds new workers, clamps growth on the slice, then evicts the youngest or fastest-growing worker: freeze, checkpoint, kill, requeue, never a failure. While the user uses the GPU, new workers start without it. Hysteresis and stepwise recovery bring it back to the profile. Transitions go to `logs/compute.jsonl` and the `limits.adaptive` event; the app shows "Throttled: you're busy" and the effective caps.
- **GPU.** The jail's `/dev` has no GPU nodes unless the active profile allows the GPU; then only the NVIDIA nodes are exposed. A watchdog enforces a VRAM cap per worker by killing the offending processes (cgroups can't limit VRAM).
- **Disk.** The watchdog caps the size of the worker's writable dirs and kills the worker past the cap. `/tmp` in the jail is a size-limited tmpfs counted toward RAM.
- **Schedules.** A default profile plus user-defined time windows (days and HH:MM ranges, which may cross midnight). The first matching window wins. The adaptive controller applies a profile switch (or the battery profile) to the slice at its next tick; memory is never lowered below current use plus 256 MiB.
- **Fail closed.** The scope's `cpu.max`, `memory.max`, `pids.max`, its slice and a process's `oom_score_adj` (1000) are read back after spawn. If they don't match, the worker is killed before its first turn.
- **Out of the agents' reach.** The config (`limits.json`) lives in the harness home, which is hidden in the jail. Only `hk limits` (and the app's compute pane) change it.
- **Proof.** `hk limits test` runs a CPU burn on every core, an over-cap allocation, and a child OOM that must leave its parent alive, inside the same kind of scope.
- **Token cost.** One line in the experimenter's brief states the active limits and budgets as facts ("up to N cores, M GB, shared by all local workers"; ≤ 5 min per command, ≤ 10 CPU-min per run), so it plans within them instead of discovering them by being killed.

Defaults (user's choice): 4 cores, 4 GB RAM, GPU on with a 3 GB VRAM cap, 512 tasks, `work/` ≤ 2 GB, 1 GB `/tmp`.

## 10. kjobs: the Kaggle runner

**Job types:** `smoke` (CPU subsample), `train` (CPU/GPU/TPU), `analysis` (CPU), `foreign` (public notebook unchanged), `package` (internet-off code-competition submit kernel; in M1), `refit` (M2).

**Spec and push:**
- A typed `JobSpec`. `kernel-metadata.json` is generated only by the harness, and is always private.
- The kernel Docker image is pinned.
- Parent artifacts are chained with `kernel_sources`.
- Each push has an idempotency key.

**Polling:**
- One poller, backing off from 30 s to 60 s to 300 s.
- Status is checked per kernel. In M0, `kernels list --mine` had no status field.
- Every Kaggle call goes through one client with a modest concurrency cap, to avoid bursts. Normal use wasn't rate limited in M0. One transient 429 window was seen, cause unconfirmed.
- Transient errors (429, 5xx) are retried with backoff and classified apart from kernel failures.
- T4×2 time bills at about 1× wall-clock (M0).
- When a job finishes: whitelisted small outputs plus the result card, and a wake event.

**Quota:**
- GPU and TPU hours are reserved before each push and reconciled against `kaggle quota`.
- CPU is the default.

**Hard guards (code, not prompts):**
- Private-only, with read-back verification. This covers kernels, and the one dataset the harness
  creates: the exact-objective champion carrier `<user>/hk-<slug>-champions`. It is never created
  with `-u/--public`, and `isPrivate` is read back before and after every version; one that is
  not private disables the carrier ([champion-access.md](champion-access.md) "Carrier").
- A command allowlist. No deletes, no `--public` / `-u`, no `datasets version --delete-old-versions`,
  no `datasets metadata --update`, no forum posting. Datasets are limited to our own carrier
  (`<user>/hk-*-champions`).
- Agent-code (build) kernels attach only our build kernels, the champion's public notebook and
  this workspace's carrier dataset: never a kernel whose script holds audit salts.
- The submission governor:
  - files are pre-validated and de-duplicated by hash
  - daily cap minus a reserve
  - the 2 finals are gated by the user
- The rules gate.
- The token lives in the keyring, is injected only into the runner process, and is redacted from all logs.
- Bound to a single account.
- A reproducibility record per scored submission.
- Crash-safe reconciliation on restart.

## 11. Scheduling and governors (M1 scope)

- **Concurrency caps:** total `claude` processes (default 3) and Kaggle job slots.
- **Sleep-on-limit:** on a usage-limit event, pause dispatch until the reset time and notify the user.
- **Loop clock:** if nothing is running and the queue isn't empty, the scheduler dispatches. This is never left to a model.
- **Category budgets:** turns per brief are capped. The auditor's drift review reports the modeling share and flags runs of non-modeling diffs.
- **M2:** cross-competition allocation by marginal gain, model and effort downshift under pressure, and learning the GPU multiplier.

## 12. Memory tiers

- **L1 raw:** bounded log tails and the event log. Never loaded whole.
- **L2 state:** contract, plan, ledger, ideas, tombstones, intel and phase summaries. All workers are briefed from this tier.
- **L3 cross-competition (M2):** priors and tested skills. They're written only when a competition ends, curated, and approved by the user.

## 13. Interfaces

- **M1:** the `hk` CLI calls the core as a Rust library, or reads the store directly. Commands:
  - `hk comp new|status|pause|resume`
  - `hk gate list|approve|reject`
  - `hk idea`
  - `hk ledger`
  - `hk jobs`
  - `hk debug context <role>`, which shows the exact prompt a worker would get
- **M2:** JSON-RPC 2.0 over a Unix socket in Codex's Thread/Turn/Item shape, with push events, for the desktop app. The protocol types are shared as a Rust crate.
- **Operations:**
  - a systemd user unit, so the daemon survives reboots
  - alerts by desktop notification
  - a phone push channel in M2

## 14. Desktop app (milestone 2)

A native Rust, GPU-rendered thin client modelled on the Claude Code desktop app: the same layout and feel, minus everything this harness doesn't need. It holds no state of its own. It talks to `harnessd` over the JSON-RPC socket (§13) and renders push events, so it can be closed and reopened at any time without affecting a run.

The reference design, with layout measurements, colour and type tokens sampled from the running Claude Code desktop app, and a component-by-component mapping, is in [app-design.md](app-design.md).

**Layout (as in the Claude Code desktop app):**
- **Left sidebar:** competitions in place of sessions, each with its live status (running / waiting on a gate / paused / limit-paused), the champion score and the gap to the frontier. Pinning, sections and search. A badge for open gates.
- **Centre:** the live transcript of the competition: every worker turn (strategist, experimenter, auditor) streamed as it happens, tool calls collapsed to one line and expandable, phase and chapter dividers with a floating table of contents, and jump-to-experiment links.
- **Composer at the bottom:** add an idea (`hk idea`), message the strategist, approve or reject a gate inline, pause or resume. Slash commands mirror the CLI.
- **Right panes, toggled and resizable:** ledger with the CV vs LB chart, ideas and tombstones board, plan with its pending diffs, jobs and Kaggle quota, diff viewer (experiment vs parent), gates inbox, and compute (live CPU/RAM/GPU per worker against the active limits profile, with a profile editor and the time-window schedule).
- **Title bar** with the competition name and phase, and icon buttons that toggle the right panes.
- **In the transcript:** a task-list card for the current step cycle (worker → lint → smoke → full → score → audit), one live activity line with an elapsed timer, result cards per experiment, and gate cards (recap plus Approve/Reject) where a turn needs the user.
- **Account row:** Claude usage meters (five-hour and seven-day) and Kaggle quota.
- **Split view** for two competitions side by side.

**Feel:** the budgets are hard requirements, measured in CI on this laptop:
- first frame under 300 ms from launch; idle RSS under 100 MB;
- smooth scrolling at the display's refresh rate on a 10,000-item transcript (virtualised list; frame time under 8 ms);
- keystroke-to-screen under 16 ms;
- **zero CPU when idle**: no polling, only daemon push events; streamed tokens are appended without re-laying-out the transcript.

**Customisation, without bloat:** one settings file (plus a settings view) for theme (light/dark/system, accent colour), UI and code fonts and sizes, density, a fully rebindable keymap with a command palette, pane layout and which panes open by default, notification rules (which events notify, quiet hours), and per-competition default views. No plugin system, no embedded editor, no browser, no terminal emulator.

**Toolkit: iced 0.14**, chosen by the user after a three-way spike against GPUI and Rune ([research/10-ui-spike.md](research/10-ui-spike.md)). Iced's gaps (text selection, scroll p99, streaming cost) are closed in `crates/hk-ui` before the screens are built.

## 15. Tech stack

- **Rust:**
  - `tokio`, `serde`/`serde_json`, `rusqlite`
  - an MCP crate (`rmcp`), `keyring`, `tracing`
  - in M2: a small hand-rolled JSON-RPC layer; the UI toolkit chosen by the §14 spike (GPUI with gpui-component first, iced as the fallback)
- **Python (`hk-kit`):** numpy, pandas, scikit-learn.
- **External, pinned:**
  - `claude` CLI
  - `kaggle` CLI 2.2.x
  - bubblewrap

## 16. Repository layout

```
Kaggle-harness/
  crates/harnessd/   # one binary: daemon, `mcp` subcommand, `hk` CLI
  kit/               # hk-kit Python package + score cell + guards
  prompts/           # role system prompts + brief templates (short, versioned)
  crates/hk-app/     # native desktop client (M2)
  docs/              # research, architecture, decision records
  eval/              # H2H-12 harness evaluation (M3)
```

## 17. Milestones

**M0, spikes (1–2 days):**
1. **Claude worker under the subscription login.** Run `claude -p` in stream-json mode with `--setting-sources` and isolation. Check that:
   - the login works
   - the fail-closed `system/init` check catches the user's RTK hook
   - hook re-injection works
   - usage and limit events can be read
2. **Kaggle loop.** Run a private CPU kernel through push, poll and output. Then check:
   - the JSON that `quota` and `submission-limits` return
   - the cost and multiplier of one T4×2 run
   - pinning the Docker image
   - `kernel_sources` chaining
3. **Sandbox and deny rules.** Confirm a worker can't read the harness directories with Bash, Read or Edit.

**M1, the core loop with the CLI, on one feasible competition:**

M1 is built in slices. S1, the shortest end-to-end path, is specified in [m1-thin-slice.md](m1-thin-slice.md); it is developed on Titanic and first run live on Google Quantum Circuit Compilation. S2 ([m1-s2.md](m1-s2.md)) adds the anti-drift core. S3 ([m1-s3.md](m1-s3.md)) adds what an unattended live run needs: git, Slack, usage pacing, crash recovery, deadlines and automatic LB probes.
- Feasibility check, then onboarding: rules gate, EDA kernel, shift-mimicking holdout, contract and CV gates.
- Public-floor alarm and gap mode (no public baseline submission under `IdeasOnly`), plus the daily frontier scrape.
- The step cycle: experimenter with the debug-resume loop, CPU smoke run, score cell, spot checks, Sonnet auditor.
- Banking and promotion, the transfer tracker, and LB probes per family.
- The single plan with plan diffs and veto timeout, the server-side tombstone gate, and `hk idea` with reserved slots.
- The strategist with `analysis_run`, writeup seeding and diverge mode. The daily intel lane.
- The research lane (§5.4): priors from past writeups via the Kaggle CLI, a literature review for each open question, ideas that must state a mechanism and an ablation plan, reproduce-first, and research memory.
- **Success test:** 5+ unattended days with no idle gaps. Every score in the ledger comes from harness scoring. CV/LB transfer is tracked. The goal is never lost (judged from the drift reviews).

**M2:**
- the native desktop app and the JSON-RPC protocol
- hackathon mode
- full Ensemble and Endgame phases, plus refit
- L3 memory
- cross-competition allocation and the M2 governors

**M3:**
- H2H-12 harness evaluation: paired A/B on competitions that closed after the model's cutoff, including a goal-drift metric
- policy tuning

## 18. Risks and open questions

- **Subscription policy.** "Ordinary, individual usage" isn't defined, and metering may return. Mitigations: concurrency caps, the unmodified binary, one account, and auth that can be switched by config.
- **Compute is the binding constraint.** About 30 GPU-h a week shared across competitions. Mitigations: CPU-first, the feasibility gate, and an honest go/no-go for GPU-heavy competitions.
- **Soft hide is tamper-evident, not tamper-proof.** That's accepted, given the spot checks and auditor review.
- **Unknowns:** Kaggle session caps, concurrent session limits and T4×2 billing are unverified. M0-2 measures them.
- **Novelty from a Claude-only setup is unproven.** M3 measures it.
- **Native UI toolkit maturity.** GPUI's API still moves and its docs are thin; iced is the fallback. The M2 spike measures both on this laptop (hybrid Intel + RTX 3050, Vulkan) before committing.

## 19. Review log (v0.1 → v0.2)

An independent Opus reviewer critiqued v0.1.

**Accepted:**
- Soft-hide scoring with a harness-appended score cell instead of local-only scoring.
- `fit(train, unlabeled)`, scorer types, and foreign jobs.
- The anti-proxy rule: banking vs promotion, LB confirmation per family, a shift-mimicking holdout, the frontier in the goal block.
- Smoke runs as CPU kernels.
- CPU-first compute and a feasibility gate.
- A single `plan.json` with plan diffs.
- The server-side tombstone gate.
- Reserved slots and deadlines for user ideas.
- A strategist with data access, writeup seeding and diverge mode.
- Foreign-notebook day-1 baseline.
- Fail-closed config check, plus explicit deny rules for file tools.
- A Sonnet auditor by default.
- One fixed working directory for cache warmth.
- Debug by resuming the session.
- The package job in M1, and EDA in a kernel.
- A systemd unit, and a veto timeout.
- Cutting M1 bloat: protocol, separate MCP crate, dual store, claims/lessons/skills, separate critic, advanced governors.

**Changed from the review:** the critic role is merged into the auditor (per-phase drift review) rather than dropped. This keeps a fresh-context drift check, which the research supports.

**Kept despite the review:** a core library boundary in M1, so the M2 JSON-RPC layer stays thin. It costs nothing extra now.
