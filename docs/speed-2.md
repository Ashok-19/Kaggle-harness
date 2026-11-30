# Speed, part 2: audit salts across kernels, and worker phases off the tick

Status: built in 0.1.9. An Opus agent reviewed the design before it was built; its changes are applied:

- **Shards:**
  - each shard has its own pending row (`_audit/<exp>/<task>/<i>`, mode `audit`) and its own slug;
  - phase 1 carries no salts;
  - the merge follows the kit's audit rules exactly;
  - each shard is checked against phase 1: its sha, its data_sha and the salt ids it was given;
  - before shards are pushed, the champion gate is re-applied;
  - a shard pushed just before a crash is adopted from its open row;
  - orphaned shard rows are given up.
- **Worker rounds:** they follow the lanes pattern.
  - The task only runs the worker and records `worker_done`, and the next `drive` does the rest.
  - The experiment lock is handed to the task.
  - `drive` and reconcile skip experiments with a live task.
  - Worker stages hold a build lane.
  - Planning runs inline only when a Claude slot is free.

The default is `audit_shards: 2`: 2 shards of 4 salts, within the 2 verify lanes.

## A. Audit-salt shards (exact-objective experiments)

**Today.** One Kaggle CPU verify kernel per experiment runs, for each candidate:
1. smoke (score salt);
2. the gate;
3. full (score salt);
4. the 8 hidden audit salts at full shots, one after another.

For invsqrt a full run is about 1100 s, so a promotion takes about 10 runs, roughly 3 h. Each run already uses the kernel's 4 cores (`workers=4`), so the only way to go faster is more kernels.

**Change.**

1. **Phase 1 kernel:** the same verify kernel with `plan.defer_audit = true`.
   - `kit.verify_staged` runs dedupe, smoke, gate and full, and stops.
   - Results that would be audited come back with `pending_audit: true`; nothing is audited.
2. **Shards.** The harness picks, per task, the pending candidate with the lowest full `cost_score`. It splits that candidate's 8 audit salts into `S = 4` shards of 2 salts each.
   - Each shard is a separate Kaggle CPU kernel: the same verify config (the build kernel attached, the candidate's zip from its output), one candidate, `plan.audit_only = true`, and that shard's salts.
   - Kit `audit_only` mode: unzip, check the sha, run only the given salts at full shots, return the per-salt `{id, cost, error}`.
   - Shards are pushed with `try_push_salted`, so they take only free sessions. An unpushed shard waits for a later tick, and each tick pushes any unpushed shard that has a free slot.
   - Shards run in parallel: 2 salts × 1100 s ≈ 40 min, against 2.4 h serially.
3. **Merge.** Once all shards are collected, the harness fills the candidate's result:
   - `audit` is the shard audits joined;
   - `salts_passed` and `salts_total` are summed;
   - `cost_audit_worst` is the max of `cost_score` and the audit costs, set only if every salt passed;
   - `spread` is (max − min) / min over the same costs.

   These are exactly the fields and rules the kit's own audit loop produces, so acceptance (`accept_task`) is unchanged.
4. **Failure.** If a shard fails at the harness level (kernel error, no result), that one shard is retried once. If the candidate fails the audit (a salt error), the next pending candidate of that task gets shards. When none is left, the doc is finished.
5. **Finish.** The merged doc goes to `verify_kaggle.json` and then the usual `finish` (`apply_results`).

**State** (in `ObjMeta`, `stage == "verify"`):
- `audit: Option<AuditRun>`: `{ cand_id, task, phase1_doc_path, shards: [{salt_ids, kernel_ref: Option, attempts, result: Option<[...]>}], tried: [cand_id] }`;
- pending rows of mode `audit`, one per shard kernel, exp-scoped. They count in `verify_busy_count`, like verify kernels.

**Salt secrecy.** Each shard script holds only its own salts, and is removed after the push (`push_salted`). Salt ids are recorded as before.

**Scope.** Experiments' verify kernels only. Ingest kernels keep the in-kernel staged audit (best per task only, already one audit per task); they could use shards later.

## B. Worker phases off the tick

**Today.** `objstep::dispatch` (first round), `no_change` and `debug_or_fail` (debug rounds) await `worker_phase` inside the daemon tick. While a worker runs (up to 45 min), the loop does nothing else.

**Change** (daemon path only; CLI `hk step` and `finish` stay inline and blocking):

- **New dispatch.** The tick spawns a tokio task that runs `objstep::dispatch` (worker + `push_build`). On completion the task does what the tick did after dispatch:
  - `close_idea` and `after_row` for an early end;
  - requeue the idea on an error.

  The tick returns at once.
- **Debug rounds.** When `drive(block = false)` reaches `no_change` or `debug_or_fail` with a debug round to run, it spawns a task. The task takes the experiment lock, runs `worker_phase`, then `push_build` or commits the failure. `drive` returns `Ok(None)`.
- **Bookkeeping.** An in-process set `WORKER_TASKS: Mutex<HashSet<(slug, exp)>>`:
  - an experiment is added before the spawn and removed when its task ends;
  - `drive` and `advance_all` skip experiments in the set;
  - the lane count for dispatch is builds in flight (stage `build` or `push_build`) plus that workspace's tasks in the set, so a running worker holds its lane.
- **Restart.** A worker cut off by a shutdown is handled by the existing reconcile path: a Running idea with no ledger row is committed as WorkerFailed "interrupted" and its idea requeued (`close_idea` with `stopping`).
- **Concurrency limits.** Claude slots (`CLAUDE_SLOTS = 3`) and the usage governor still bound the workers, and `acquire_slot` waits inside the task, not inside the tick. Memory admission (adaptive) still applies at worker start.

## Not changed

- Acceptance rules.
- Salt counts.
- The Kaggle session cap (4).
- The lane counts (2 build, 2 verify).
