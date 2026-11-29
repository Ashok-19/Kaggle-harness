# Integrating exact-objective competitions into the loop (Quantum first)

This plan wires the exact-objective scorer ([quantum-onboarding.md](quantum-onboarding.md)) into the step cycle. It follows an Opus critique of the first draft (2026-11-28). The competition is deterministic, so it uses `EnsembleAllowed` ([m1-s3.md](m1-s3.md), "Public work and local optima"): public artifacts are re-verified and banked per task, never trusted.

## Data model

**Comp** (in `comp.json`, pinned at onboarding):
- `scorer: exact_objective`, `metric: geomean_ratio`, `direction: max`
- `tasks: [invsqrt, dqi, dfthcsos]`
- `reference_costs` (measured on Kaggle)
- evaluator path and `evaluator_sha`, plus `data_sha`
- `score_salt`

**Audit salts.** At least 8 per candidate, drawn fresh each time. They are stored in the harness home and never shown to workers. Workers only ever see `score_salt`.

**Per-task bank** (`bank_tasks.jsonl`):
- One entry for every verified artifact.
- Each entry records `{task, source (exp id or public kernel ref + version), sha256, cost_score, cost_audit_worst, salts_passed, licence, path}`.

**Per-task champions.** Each task's champion is a pointer into the bank. The overall score (the geomean of reference/cost over each task's champion) is **computed on read** and never stored. The ledger records the log-ratio for each task.

**Ideas** carry their target task. `hk step --task` only overrides it.

## The cycle for one experiment

An experiment is one task and one generator. `build(out_dir)` is either a constructive compiler (seconds) or a checkpointed search of up to about 8 h. It may emit up to 3 candidates per task, each with a self-reported proxy cost. A parameter sweep lives inside one build; it is not N experiments.

1. **Build kernel** (agent code only, no evaluator):
   - Per-experiment slug: `hk-<slug>-<exp>-build`. A slug that is never pushed again keeps serving its output.
   - The only source is the task champion's ([champion-access.md](champion-access.md)): the workspace's private champion carrier dataset `<user>/hk-<slug>-champions` (preferred), our own `hk-<slug>-eNNNN-build` kernel, or the champion's original public notebook. It is never an ingest, verify or re-verify kernel, whose scripts hold audit salts, and never another dataset. `kjobs::check_build_sources` enforces this at push. The build cell finds the bytes by the bank sha, copies them to a private read-only dir, and the child gets only `hk.champion_path(task)` and `hk.champion_info(task)`. A failed resolution never fails the build; it is recorded as `champion_used`.
   - The docker image is pinned to the metric's digest.
   - Timeout: up to the session limit; the build checkpoints using `hk.time_left()`.
2. **Verify job** (harness code only, on the downloaded artifacts; their sha256 is checked against the manifest):
   - **Where it runs:**
     - Every task is verified in a Kaggle CPU verify kernel (`hk-<slug>-<exp>-verify`, 4 verifier workers, the build kernel attached). Local is light ([adaptive-compute.md](adaptive-compute.md)): nothing is verified on the desktop, and `run_tool` refuses `verify` before spawning. `desktop_tasks` defaults to `[]`, and older workspaces are migrated at serve start.
     - The artifacts stay in the build kernel's output (`kaggle:<build kref>:hk_artifacts/<zip>` in the bank); zip assembly fetches champions on demand, within the local download cap.
     - **Champion carrier.** Champions that none of our build outputs serve (public rows, local-only rows, dead paths) are uploaded from their local zips to one PRIVATE dataset per workspace, `<user>/hk-<slug>-champions`. The upload happens after promotions (debounced, in the background) and at serve start. The bank row records `carrier`. Build, re-verify and assembly prefer the carrier over a public notebook that may vanish. A public path that stops serving its bytes is marked `path_dead` and never retried. See [champion-access.md](champion-access.md) "Carrier".
   - **In order:**
     - smoke-verify every candidate;
     - full verification only if the smoke cost is below 1.02 × the task champion;
     - audit salts only for candidates that improve under `score_salt`.
3. **Acceptance** (deterministic; no bootstrap). A task is promoted only if all of these hold:
   - it passes every audit salt at full shot count;
   - its worst-salt cost beats the champion by more than 1e-4 relative;
   - for dqi, the gain is larger than the spread observed across salts.

   Every verified artifact is banked, promoted or not.

   A build whose every candidate is already banked (the same sha, e.g. the champion copied unchanged) spends no verify kernel: the first time the worker is resumed with that news; otherwise the experiment is committed as scored with `no_change: true`. Mixed builds verify only the new candidates. Rows built on a champion with a public origin keep licence `own` and carry `attribution.derived_from`.

**What workers see.** Locally (the jail): `work/` (writable), the slim data mirror `data/comp/` and the champion views `champion_view/<task>/<sha12>/` (both read-only binds: Read allowed, Edit/Write denied). A view holds the champion's task files and a `champion.json` (sha, costs, source, licence, attribution, files; never salts); `work/_sample/hk_config.json` → `champions` maps each task to its view or to the reason it has none, which `hk.champion_path` raises. Views are built only from local zips that already exist (never downloaded), sha-checked, at most `limits.local.artifact_mb` extracted per task (gq's dqi, 589 MB extracted, is kernel-only) and 300 MB together. In the build kernel: the competition data and the champion's bytes, as above. Never: the bank, `artifacts/`, salts, the evaluator copy outside `_sample/`, other kernels' outputs.

**Lanes and concurrency.** There are N build lanes and `verify_lanes` (default 2) verify lanes shared by verify, ingest and re-verify kernels, so verifications never wait behind long searches. The session governor bounds the total (2 build + 2 verify ≤ 4 CPU sessions). Kaggle's binding limits are concurrent sessions and the 12 h session cap; CPU time is not.

**Local checks.** Workers check locally with `run_local.py --mode smoke --workers 1` only: the PreToolUse hook and `run_local.py` refuse `--mode full` and more workers, the Bash tool stops a command after 5 min, and the watchdog ends a run's tools past 600 CPU-seconds. Full shots belong to the verify kernel.

## Submissions

- **Assembly.** `submission.zip` is built on the desktop from the per-task champions (a light, budgeted helper job; artifacts over 100 MB stay on Kaggle). A zip is only built in a kernel when explicitly asked for.
- **Validation.** Before upload, the evaluator's file checks run on the exact zip bytes (glob uniqueness, nlink, register limits, npz headers).
- **Probes.** Each probe changes exactly one task relative to the last zip that scored. A Kaggle error therefore points at one task, and one rare failure can't zero the whole submission unnoticed.
- **Limits.** At most one probe per new task champion. Keep a reserve of 2 submissions a day.
- **Finals.**
  - The best geomean.
  - A hedge built from the per-task champions with the most salts passed (16 or more).

## Public artifacts (`EnsembleAllowed`)

- **Ingest.** On day 1 and then daily, the harness snapshots the code, version and licence of the top public notebooks into the workspace (authors can delete versions). One Kaggle ingest kernel attaches their outputs, extracts one artifact per task and verifies it; the harness banks the results with the kernel's output as the artifact's home. Nothing is downloaded or verified locally.
  - Expected first result: from 1.0 to about 33.3, confirmed by one LB calibration probe (expect ±0.5%).
- **Licences.** Kaggle's default licence is Apache 2.0, which is compatible with the winners' licence. Anything else is refused.
- **Credits.** Attribution is recorded for the writeup.
- **Late releases.** Public outputs are pulled again at T-24h.

## Strategy

- **Allocation.** In a geomean, a 5% cost cut is worth the same on every task. Allocate experiments by expected log-cost reduction per compute hour: recent yield per task (a bandit) × headroom (distance to the best LB/public cost and to rough lower bounds).
- **Prize.** The per-task prize rewards specialising on one task; the goal block shows it.
- **Minor-gain trap, per task.** If the total log-gain over a task's last 8 runs is below 0.5%, that task switches to diverge mode: a new construction, not a re-tune. The family is the construction type, labelled by the strategist and checked by the auditor.
- **Auditor.** It runs only on per-task promotions and flags. It checks for:
  - seed grinding (no-op padding, near-identical candidates)
  - salt-specific code
  - verifier-bug exploits, which get a tombstone plus a user gate
  - claims that don't match the evidence

## Data drift

If `data_sha` changes (for example kickmix moving to PyPI), every banked cost becomes void. The harness then re-verifies the bank automatically in Kaggle re-verify kernels (one per task, attaching the kernels that hold its artifacts; a public artifact is re-extracted from its source and its sha256 checked) and blocks probes until that's done. A row no kernel serves any more is marked `local_only`: it is never verified locally, and a `local_only_drift` user gate asks the user to leave it void. `find_comp_dir` must handle the new layout.

**The desktop mirror** (`data/comp/`) is slim: only the evaluator's marker dirs (`sample_submission/`, `verifiers/`) and `kickmix/`, at most 200 MB. That is what zip assembly, the workers' smoke checks and `data_sha` read. Never `dqi.kmb`.

## Order of work

**Before the first live run:**
1. Per-task bank and champion pointers, with the geomean computed on read.
2. Ingestion and per-task verification of public artifacts.
3. One LB calibration probe.
4. Desktop zip assembly and rules validation (the only objective work that stays local).
5. Hidden audit salts and the worst-salt promotion rule.
6. Docker image pin.
7. Python 3.13 in the jail, exposed as `HK_PY` (uv's cpython-3.13, read-only).
8. Per-experiment kernel slugs.

**Before unattended runs:**
- the build/verify split
- the two lanes
- one-task-delta probes
- re-verification on a `data_sha` change
- the deterministic acceptance and auditor rules

**Later:**
- continuation experiments
- the yield bandit
- the per-task minor-gain trap
- the final-pick hedge
- the T-24h public pull
- the T-7d reproducibility snapshot
