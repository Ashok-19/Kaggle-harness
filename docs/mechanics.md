# GPU runs, code competitions, time/group CV, concurrent experiments

This design comes from an Opus review with web research (2026-11-29). It has equal priority with the [research lane](research-lane.md).

**User decisions (2026-11-29):** build P0 and P1; **0 h of GPU reserved for the user**, so the harness may use the whole weekly quota; **2 lanes** per competition; an unknown hidden-test size is **asked at kickoff**.

## Bugs to fix first

- **Time budget.** `time_budget_s` is 30,000 s for holdout kernels, but full runs are pushed with a 3 h timeout and smoke runs with 30 min. `hk.time_left()` over-reports, so code that saves progress by time is killed before it predicts.
- **Session governor.** It lives in one process only. After a restart, `collect()` releases sessions it never took, and kernels still running on Kaggle are not counted.
- **P100.** `Accel::P100` is still offered, but Kaggle retired P100 on 15 Sep 2026 and silently swaps in T4×2.
- **Kernel slugs.** Holdout experiments share the two slugs `hk-<slug>-smoke|full`. Each push replaces the previous output, so trained models can't be chained to later kernels and recovery has to guess which version is current.
- **Missing contract fields.** `gpu_hours_week` exists only in the kickoff draft. There are no CV or code-competition fields in `Comp`.
- **Split.** It is stratified or random only and reads only CSV. There is no adversarial validation.
- **Score cell.** It assumes the test rows are available at fit time, which isn't true in code competitions.

## 1. GPU experiments

**Who decides.** A model says whether an idea needs a GPU and estimates the hours (0.25–9 h). The harness (`gpu.rs`) chooses the accelerator and the timeout and admits the run. A GPU is used only when all of these hold:
1. The competition's `gpu_hours_week` is above 0. This moves from the kickoff draft into `Comp`.
2. A code scan finds GPU-capable training: torch, TensorFlow or JAX, or gradient-boosted trees with GPU parameters at rows × columns ≥ 1e7.
3. The reservation fits.

**Quota ledger** (`gpu_ledger.jsonl`).
- **Pool:** the `kaggle quota` total minus the user's own reserve.
- **Per-competition cap:** the kickoff number. If the caps add up to more than the pool, they are scaled down, and competitions in ensemble or endgame count double.
- **Admission:** reserve min(estimate × 1.3, 9 h). The run starts only if that fits the competition's remainder and leaves at least max(1 h, 10%) of Kaggle's remaining quota free.
- **Pacing:** a competition's use so far may be at most cap × min(1, 1.5 × the share of the week elapsed), plus one run.
- **Reconcile:** after each run, against `kaggle quota`, learning the billing multiplier per accelerator.

**Run flow.**
1. Local check.
2. CPU smoke on a subsample.
3. GPU full run, with the timeout set to the reservation. The kit's budget is 0.85 × timeout minus the predict time, so training stops in time to still predict.

The local RTX 3050 (capped at 3 GB) is used only for `run_local.py` with `HK_DEVICE=cuda` inside the jail. It never trains. While the user uses the GPU (≥ 512 MiB of their own VRAM), new local runs start without it, and a worker whose VRAM no longer fits is evicted and requeued ("GPU needed by you"), never killed piecemeal ([adaptive-compute.md](adaptive-compute.md)). The watchdog asks nvidia-smi only when the dGPU is already awake.

**Kit.**
- `hk.DEVICE`, `hk.N_GPU`
- `hk.amp()`: fp16 with a gradient scaler
- `hk.parallel_folds()`: fold k runs on GPU k % 2
- peak VRAM and RAM recorded on the result card
- a lint rule refusing hard-coded `.cuda()` and `device="cuda"`

**Edge cases.**
- GPU reruns compare scores within a tolerance, not prediction hashes.
- When quota runs out, GPU ideas wait for the reset and CPU ideas continue.
- A GPU training idea is never moved to CPU unless it is marked `cpu_ok`.
- Push errors about capacity are requeued, not counted as failures.

**Not built.** Batch-size autotuning, TPU, a distributed-training launcher, kernel cancel (the CLI has none; the timeout is the cap).

## 2. Code competitions: the package job

**Contract** (`Comp.code`, user-approved). CPU and GPU runtime limits, rerun hardware, internet off, output file name, mode (file or the `kaggle_evaluation` gateway), the hidden test row count, and runtime noise. Each value must quote the Code Requirements page.

**Training side.**
- The full run also saves the model: the solution may define `save` and `load`, with joblib as the default. The output is `hk_model/` plus a manifest of hashes, `pip freeze` and the kit hash. A per-experiment slug keeps it attachable through `kernel_sources`.
- In code competitions, `fit()` sees only the holdout's unlabeled features. Anything that uses test rows moves into `predict`.
- Under time CV schemes (`time`, `group_time`), `fit()` also gets only the holdout's features, never test rows: test lies in the future, so using it would leak future statistics into the holdout score (review B6d, Dec 2026).
- The holdout passed to `predict` has exactly the test set's feature columns, in test's order. Columns only in train stay in the fit frame. Excluded columns (`comp.exclude_features`) are dropped everywhere before solution code runs.

**Package assembly.**
- `kernel::assemble_package` is deterministic, with no Claude.
- It combines the kit's inference part, the solution's `load` and `predict`, and a package cell.
- It runs offline, takes the training kernel (and a wheels kernel if needed) as inputs, and uses the rerun hardware.
- In gateway mode, `predict` is wrapped in the competition's inference server, branching on `KAGGLE_IS_COMPETITION_RERUN`.

**Wheels.** Only for imports the pinned image lacks. An internet-on CPU kernel `hk-<s>-wheels-<hash>` runs `pip download`, and its output is installed with `pip install --no-index --find-links`.

**Rehearsal.** Kaggle requires a completed run before submitting, and that run doubles as the rehearsal.
- It times `predict` on holdout features resampled to 5% and 20% of the hidden row count, and projects the runtime.
- It feeds messy input: shuffled rows, unseen categories, NaNs, changed dtypes.
- **Gate:** projected runtime × 1.1 + noise ≤ 70% of the limit, peak RAM ≤ 80%, and a valid output file.
- If the hidden row count is unknown, it is asked at kickoff.

**Submit and poll.**
- `kaggle competitions submit <comp> -k user/slug -v <version> -f <file> -m "hk <exp> <sha>"`.
- The harness polls `competitions submissions` itself, without `--wait`.
- At most one pending code submission per competition.

**Failure classes.**

| Error | Action |
|---|---|
| Timeout | Scale future runtime projections by 1.25× and block that package until it's faster |
| Exceeded allowed compute | Fix RAM, disk or data-source use before resubmitting |
| Threw exception | Rehearse again with harsher messy input; tombstone after 2 |
| Scoring error | Fix the output format |

Every failure uses a daily submission. The governor counts them, deduplicates packages by hash, and refuses a package hash after 2 failures.

**How it fits the rest.**
- An LB probe is a package submission.
- Final picks must be submissions that scored. At T-72h, any unscored default finals are packaged and submitted, and 2 slots stay free on the last three days (§6).
- The bank's blend becomes a spec: members plus holdout-fitted weights, the blend rule, and for accuracy/F1 the harness threshold and the classes. The package runs every member (their `predict_proba` for the label rules), and rehearsal sums their runtimes. The stacker is not used in code competitions.
- If the visible test has fewer than 1,000 rows, the probe's test-derived statistics are ignored and the CV scheme must be confirmed from the data page.

**Not built.** Uploading models as datasets, retrying a failed submission unchanged, custom Docker images.

## 3. Time-series and grouped CV

**Split record.** `split.json` gains a `scheme`: random, stratified, group, stratified_group, time or group_time, with its columns, gap, horizon, purge and embargo, plus a time or group key per row.

**Holdout.**
- **Time:** the last stretch of train, as long as the test span. Train rows inside the measured train→test gap before the cutoff are dropped, as fold −2. The holdout covers at least max(test span, 10% of rows).
- **Group:** whole groups are held out, in the share that matches the unseen-group share of test. Classification uses StratifiedGroupKFold.
- **Group_time:** one calendar cutoff for all series. Series that appear only in test are held out entirely.

**Folds.**
- Expanding time windows with the same gap.
- Purge plus embargo, at max(gap, label horizon).
- The kit gains `hk.cv_splits(df)` for train/validation index pairs; `hk.folds` stays for random and stratified schemes.
- A lint rule refuses KFold, ShuffleSplit or a shuffled `train_test_split` under a time or group scheme.
- In gateway mode, the holdout is predicted in time order, in batches the size of the gateway's.

**Acceptance.** It uses a block bootstrap by group or time unit, because a row bootstrap overstates confidence when rows aren't independent.

**Choosing the scheme.** The probe runs adversarial validation: a gradient-boosted classifier separating train from test, 5 folds, at most 200k rows, ID excluded.

| Signal | Scheme |
|---|---|
| AUC below 0.6 and no time or group flags | Stratified |
| Time or group flags, or a time or group column is the top distinguishing feature | That scheme |
| AUC ≥ 0.7 with no structure | A holdout of the train rows that look most like test, offered as an option only |

The split reports a mimic score: how well the classifier separates the holdout from test, compared with a random holdout. It is shown at kickoff.

**User gates and split epochs.**
- CV is confirmed at kickoff.
- A later change comes only through `cv_change_propose`, from the auditor on a transfer break or from the strategist. It opens a gate that never auto-applies.
- Approval starts a new split epoch. Ledger rows carry the split hash, and acceptance, champion, bank and blends stay within one epoch.
- The champion and the top 5 banked runs are rerun on CPU under the new split. Lanes drain first.

**Not built.** Combinatorial purged CV, automatic scheme switching, adversarial weighting by default, nested CV.

## 4. Concurrent experiments per competition

- **Slugs:** `hk-<s≤28>-<exp>-s|f|p` for smoke, full and package. One pending row maps to one experiment.
- **State machine:** the holdout step becomes a saved state per experiment, as in `objstep`: worker, lint, smoke, full, scored, audited, applied. The daemon advances every experiment without waiting on any one of them.
- **Lanes:** 2 per competition by default; at most 1 of them on GPU. One extra CPU lane is kept for harness jobs: split, probe, verify, package rehearsal.
- **Claude slots:** held only while a worker writes or debugs code.
- **Apply queue:** one per competition, processed in order under a file lock.
  - Results are applied in the order they finish.
  - The audit runs before acceptance, and acceptance is checked against the current audited champion.
  - A run is promoted only after its audit passes.
  - Acceptance is recomputed when applied, from banked predictions.
  - The card records the champion at dispatch and at apply.
- **Dispatch rules:**
  - At most 1 run in flight per family and parent.
  - The idea gate also checks running ideas.
  - Exploration quotas count runs in flight; the trap and stall counters count finished runs only.
  - The tightening acceptance threshold counts runs in flight too.
- **Kaggle sessions:** lock files that work across processes and are rebuilt at start from pending rows.
  - Caps: 2 GPU and 5 CPU sessions (Kaggle allows 5 concurrent CPU sessions). A "too many sessions" error lowers the cap by 1 for an hour.
  - Fair share (0.1.15): while other competitions wait for a kind of session (a refused take leaves a marker, fresh for 2 min), a competition holds at most ceil(cap / competitions wanting it). With two competitions that is 3 of 5 CPU sessions and 1 of 2 GPU sessions.
  - Opportunistic work (analyses, public imports) takes a session only while 1 more stays free, checked under the same lock.
  - A reaper in the service's upkeep polls every held kernel older than 10 min, every 5 min. A finished kernel is released, and so is one Kaggle has not known for 3 rounds. Paused competitions and interrupted jobs therefore don't hold sessions until their TTL.
  - A lane whose kernel is unknown to Kaggle (3 polls, 20+ min after the push) or 1 h past its timeout ends with a failure.
  - A kernel that still holds a session is never pushed again: a running one is refused, and a finished one releases its session first. Otherwise a re-push waits for a slot its own kernel holds, and the loop that would collect it deadlocks.
- **Never waiting inside the tick (0.1.15):** a tick runs inside a Tokio task-local marker (`daemon::in_tick`).
  - Inside it, a Claude slot, a Kaggle session or local admission that isn't free right now is a "busy" error. The tick retries in 30 s. A busy audit is not counted as an attempt.
  - Spawned tasks don't inherit the marker, so background worker rounds, the planner, the probe, the CLI and the tool server still wait normally.
  - Champion audits run in a spawned task, so they still reach a verdict before any probe.
  - The public frontier tracker defers when no session is free. See [public-frontier.md](public-frontier.md).
- **Locks (0.1.15):**
  - The experiment lock is a `flock` on `jobs/<exp>/lock`. It is never deleted and dies with its holder.
  - Objective state, `ideas.jsonl` and `lib.json` change only through locked read-modify-write; no lock is held across an `.await`.
  - The background planner and the automatic probe are per competition.
  - The loop's wake-up is a per-competition `Notify`.
  - The Kaggle CLI has separate permits for transfers (3) and control calls (4).
- **Push adoption (0.1.15):** builds, verifies and audit shards write `pushing.json` (the kernel ref and the code's sha, never the code) before a push. After a crash, a kernel on Kaggle with exactly that code is adopted instead of pushed again.
- **Salted scripts:** verify, re-verify and ingest scripts are written only once a session is held, and removed after the push, whether it succeeded or failed.
- **Idempotent pushes:** the key is experiment + mode + code hash. After an unclear push error, `kernels status` is checked before pushing again.

**Not built.** More than 2 lanes by default, SQLite, speculative runs, reliance on cancelling kernels.

## 5. Local compute: light, and yielding to the user

Full details in [adaptive-compute.md](adaptive-compute.md); architecture in [architecture.md §9.1](architecture.md).

**Local is light.** Heavy CPU work (exact-objective verify, ingest, re-verify) always runs in Kaggle CPU kernels; `run_tool` refuses `verify`, `extract` and `train` before spawning. Local helpers have per-class budgets (wall-clock, CPU-seconds, 1 core, RAM) enforced by a helper scope and `prlimit`; worker Bash commands stop after 5 min, a run's tools after 600 CPU-seconds. Downloads pass one gate: per-kind caps, free disk ≥ max(10 GB, 10 %), the harness home ≤ 5 GB, and `prlimit --fsize` on the kaggle CLI.

**What exact-objective workers see.** `work/` (writable), plus two read-only binds: the slim data mirror and the champion views (`<ws>/champion_view/<task>/<sha12>/`, [champion-access.md](champion-access.md)). Read-only binds are readable (Read is not denied) and never editable (Edit/Write denied, bwrap `--ro-bind`). One resolver, `objective::champion_access`, decides what is exposed (verified rows under an exposable licence; public bytes never under an ideas-only policy) for the view, the build kernel and the brief.

**The whole harness has one share.** All scopes run in `hk.slice`; the active profile ("4 cores, 4 GB, GPU on" by default) caps the slice's total. Each scope keeps the profile as its own cap.

**Adaptive.** While local work runs, the controller samples the user's own pressure every 2 s and parks when idle:
- **CPU ladder** (C1 busy ≥ 4 of the user's cores, C2 heavy ≥ 8, C3 saturated ≥ 14): the slice's quota drops to what is left (never below 1 core) and new helper/worker admissions are held at C1/C2. It recovers one level per 30 s of calm, the quota climbing 2 cores per step.
- **Memory ladder** (M1 tight < 3 GB free, M2 critical < 2 GB, M3 emergency < 0.75 GB, or the user's own PSI): hold admissions, clamp growth on the slice and reclaim page cache, then evict one worker (helpers, then a fast grower, then the youngest) with a 20 s cooldown, or everything at M3. A clamp still hit after 60 s becomes an eviction (with swap off a clamped process stalls).
- **Eviction** is freeze (milliseconds) → checkpoint from the transcript → kill → requeue: `WorkerEnd::Interrupted`, no debug round, no loop count. Claude workers are never frozen longer.
- **Flap guards:** each recent eviction raises the admission threshold by 1 GB; more than 3 in an hour holds new local work for 10 min (one notification). After an eviction, at most one new worker per 60 s.
- **Notifications:** Slack only for an eviction, a hold over 30 min, or the hold-only guard; at most one per hour, never in quiet hours. A yield or quota change is never notified.

## 6. Endgame: final picks and the refit (wave-2 E2)

At T-72h the final-pick gate opens with 2 picks by holdout (`bank::default_finals`) and each pick's sealed-vault score (`vault::check_picks`). **Finals are never submitted without the user's approval**; an unanswered gate closes at the deadline with nothing submitted.

**Refits are compute only.** While the gate is open, `refit::advance` runs on every loop tick (`daemon::final_pick`):
- Each pick (each member of a pick that is a harness blend; at most `REFIT_MAX_KERNELS = 6` kernels in all) gets a CPU refit kernel: the full run's exact `kernel_solution.py`, trained on fit + open holdout (the canary, when a split has one, is part of the open holdout here), predicting the vault rows and test. Its timeout is 1.25 × a full run's.
- A refit data kernel (`kit/isolate_job.py`, `mode="refit"`) cuts `hk_data_refit.parquet` (labelled fit + added rows) and `hk_data_vault_x.parquet` (vault features, no labels). The refit kernel attaches only that output, never the competition: no vault label is ever on its machine.
- **Fold ids:** `hk.cv_splits` drops rows without a fold, so the refit kernel's split gives the added rows folds (`refit::refit_split`): a stable hash of the row's group or id onto the existing folds; under a time scheme one new, last block. The vault rows are the refit's "holdout".
- **Time schemes:** vault blocks sit between open holdout blocks, so a refit trained on later open blocks would see the vault's future. Under `time` / `group_time` the refit adds only open rows earlier than the first vault row minus the purge (`refit::refit_rows`); if none qualify the picks are "as-is only". The gate shows how many rows were left out.
- **Frozen iteration counts:** `hk.freeze(name, value)` records the value in a full run (`res["frozen"]`, in the run's result) and returns it; in a refit (`hk.MODE == "refit"`) it returns the recorded value × `REFIT_ITER_SCALE = 1.0` and fails on an unknown name.
- **Eligibility in code** (`lint::refit_eligible`, AST): any early-stopping construct (`early_stopping_rounds`, `n_iter_no_change`, `early_stopping=` other than False, `early_stopping(...)` callbacks, `EarlyStopping`, CatBoost `od_*` / `use_best_model`, sklearn `HistGradientBoosting*` without an explicit `early_stopping=`) must sit in a top-level function that calls `hk.freeze`. Embedded hklib modules are checked too. A solution that calls `hk.freeze` needs a full run that recorded its values. Otherwise, and for code, adapter and exact-objective competitions, and splits without a vault: "as-is only".
- **The check** (`vault::check_refit`): refit vs as-is on the vault by paired (block) bootstrap. The refit is recommended unless it loses with P ≥ 0.8 or its test predictions agree below 0.95 with the as-is pick (Pearson; label agreement for accuracy/F1), which means a broken refit. A blend's refit uses the blend's weights on the refitted members.

**The gate is updated as refits finish** (`ops::update_open_gate`, `refit::report`): `refits.<exp>` holds `running` / `as-is only` / `failed` / `done` with the vault numbers, the recommendation and the refit file's sha256; `choices.<exp>` starts at `asis`; `refit_plan` holds the row counts and the submissions needed. Each update changes the gate's rev, so an app approval of an older view is refused as stale. A Slack/desktop post says when each refit is ready.

**The user chooses per pick.** `hk gate choose <slug> <gate> <exp> asis|refit` or the app's `gate.choose`; only a finished refit can be chosen, and the harness never changes a choice. Approving the gate submits the chosen file per pick (`ops::final_files`): the refit only if it was chosen and its file still has the sha256 the gate showed; otherwise the as-is file, and the user is told why (refit not finished, still running at approval, or file changed). Submission messages say `final-pick holdout` or `final-pick refit`, so the two are told apart when ticking finals on Kaggle.

**Submission budget.** A refit file is a new upload, so it needs a daily slot before it can be ticked as a final. From T-72h automatic LB probes always leave 2 slots free (`ops::auto_reserve`), so the approval has room on any of the last three days; approving early leaves a day to fix a problem.

## Order

1. **Foundation:** per-experiment slugs, a restart-safe cross-process session governor, the time-budget fix, the accelerator list.
2. **CV:** schemes, epochs and the block bootstrap.
3. **GPU:** ledger, admission and kit helpers.
4. **Package job:** needs 1 to chain models and 3 to reserve GPU hours.
5. **Parallel lanes and the apply queue.**

GPU hours are reserved at push, not at dispatch. Code competitions keep a weekly `package_reserve_h` (default 1.5 h) for rehearsals.

## Still unverified

- T4×2 billing at 1× (measured once in M0).
- Kaggle's concurrent-session caps.
- Whether hidden reruns use the weekly quota.
- Whether script kernels can be submitted to code competitions.

The first live code competition should measure each of these.
