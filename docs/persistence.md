# Persistence: keep workers on the problem (exact-objective competitions)

Status: built in 0.1.11. An Opus review found 4 blockers and 10 more issues; all are fixed:

- **No reads through symlinks:** worker files (shared modules, analysis scripts, `solution.py` in builds, lint and submit) are read only through `paths::worker_file`. The experiment folder must be a real directory, the file a regular file (no symlinks), and its resolved path inside the folder. Shared modules are compile-checked from the bytes, never the path.
- **The library lives in `<ws>/shared/lib`:** harness-owned and read-only inside the sandbox. `PYTHONPATH` is `_sample` plus `shared`, not all of `work/`. Descriptions are one plain line, plumbing is refused, a taken name gets a new suffix, and briefs list at most 10 entries.
- **`kaggle_analyze`:**
  - it waits 4 minutes by default, 8 at most (the MCP client's limit is 600 s);
  - every reply after a push carries the handle, and handles are validated strictly;
  - analysis numbers are claimed atomically;
  - it pushes only while 2 sessions are free (`try_push`);
  - a pending row of mode `analysis` lets the loop settle it and release its session;
  - polls with a handle don't count against the budget;
  - the reply says when no champion could be attached.
- **Submit rules:** `refuted` needs a number in its evidence, and `blocked` is accepted only after at least one `kaggle_analyze`.
- **Tombstones:** the claim is scoped to the task, the reason is short, and the evidence goes into the evidence list; ids are taken under a lock.
- **Requeue instead of close:** a usage limit, a memory preemption or a shutdown in a background round requeues the idea, with no ledger row (stage `requeue`). This fixes a 0.1.9 regression that closed such ideas. A usage pause before a pivot requeues too.
- **Family table:** the family comes from the idea record, and refutations are counted from worker tombstones per experiment.
- **Session length:** worker rounds get 60 minutes.

## Why

After 54 experiments on gq there were no promotions:
- dfthcsos workers refuted ideas fast and correctly, but the strategist kept proposing the same family;
- dqi workers couldn't see the champion (589 MB unpacked, over the 300 MB local view cap) and had no way to run anything heavy, so they copied it ("Step 1 not performed");
- every worker started without tools, because there was no `.kmb` parser;
- the harness accepted any of these endings as final.

Research on automated-research loops points the same way: autoresearch, pi-autoresearch, OpenEvolve, ShinkaEvolve, AIDE, R&D-Agent and AlphaEvolve. Code decides when a round is over, a refutation needs a measured number, cheap stage-1 checks come before heavy ones, and a code-kept ledger stops repeats.

## What is enforced in code

1. **Structured submit** (`experiment_submit`, exact-objective competitions only).
   - `outcome` is one of `candidate`, `refuted` or `blocked`.
   - `evidence` (at least 30 characters) is required for every outcome: the Step-1 number and how it was measured.
   - `claim` is required for `refuted`.
   - `refuted` and `blocked` skip lint and the build entirely, so no kernel is spent.
2. **Refutation as a dead end.** `refuted` becomes a tombstone with the claim, the evidence and the experiment. New proposals that match it are refused by the existing similarity check, and the strategist's brief lists it.
3. **Pivots.** After `refuted` or `blocked`, the worker is resumed in the same session with a short push: pivot to the nearest variant the evidence does not kill, measure, and submit again.
   - The session is resumed while it's still cached, so a pivot costs little.
   - `MAX_PIVOTS = 3` per experiment, and none while the usage governor says wait.
   - After the last pivot, the experiment closes as WorkerFailed, with "refuted: …" or "blocked: …" in its failure text.
4. **No-change rounds** now say plainly: "a copy of the champion is not a result: implement, or submit refuted or blocked". The byte-identical skip from 0.1.8 stays.
5. **`kaggle_analyze`** (an async worker tool, at most 6 per run).
   - It runs `<exp>/<script>.py` in a Kaggle CPU kernel, wrapped as a build: `build()` execs it. The champion is attached exactly as for a build (`champion_access`, `check_build_sources`) and the kernel is private.
   - It waits up to 25 minutes and returns the last 6000 characters of output, or a handle to keep waiting on.
   - Objective worker sessions get 90 minutes; they run off the tick since 0.1.9.
6. **Shared tooling library** (`toolib.rs`). `experiment_submit(share=[{path, about}])`:
   - compile-checks the module under the local limits and copies it read-only to `work/lib/<name>.py`;
   - records its sha256 in `<ws>/lib.json`, outside `work/`;
   - lists it in `work/lib/INDEX.md` and in every later brief.

   `from lib import x` works locally (`PYTHONPATH` includes `work/`). Builds and analyses get the modules they import bundled into the script, transitively, and checked against the recorded sha.
7. **Family table in the goal block** (code-kept), per family: runs, no gain, refuted, blocked, promoted. A family is the idea family, else the task plus the first two words of the idea.
8. **Imports: one kernel per task.** Up to 3 run in flight, only while 2 Kaggle sessions are free. Tracker rows are per (ref, version, task), and an older all-task row still covers every task.

## Token efficiency

- Pivots and debug rounds resume the cached session.
- Nudges are short and fixed-form.
- The analysis returns only the end of the log.
- The family table and the library index are a few lines each.
- `refuted` and `blocked` cost no build kernel.

## Anytime builds (research item 2)

45 of 47 builds finished in under 5 minutes of a 39,600 s budget. Builds now start from the champion and keep improving it while time is left.

- **`hk.seed_artifact(task)`** returns the champion's files as `{path: bytes}` when `champion_access` attached them (locally and in the build kernel), else None.
- **`hk.anytime(step, state, budget_s=None, cost=None, best=None)`** calls `step(state) -> (state, candidate | None)` until `hk.time_left()` minus a 60 s margin and 1.5 × the slowest step, keeps the lowest-cost candidate under the worker's own cost function, checkpoints it to `out_dir/c0` with its cost in `proxy_costs.json` (at once, then at most every 30 s, and at the end), and returns it. A failing step ends the search with the best so far. Locally it stops after 30 s.
- **Backwards compatible:** a plain `build()` runs unchanged. A pure construction sets `SEARCH = False`.
- **Result card:** `build.budget_share` (build()'s seconds over its budget), `build.search` (`hk.anytime`, `off (SEARCH = False)` or `none`) and the search stats per candidate, as the build child reported them.
- The brief tells workers to use the budget where the task allows search.
