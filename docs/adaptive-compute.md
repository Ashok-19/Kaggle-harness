# Adaptive local compute: yield to the user, never crash the laptop

This design comes from an Opus review with online research and probes run on this laptop (2026-11-29). It extends [architecture.md §9.1](architecture.md) and replaces the fix proposed for audit item G29 in [readiness-audit.md](readiness-audit.md).

**The user's request:** "make sure the harness can dynamically adjust the compute based on available so that it stays dynamic, and i dont experience crashes when i suddenly do heavy work on my own".

**A second request from the user (2026-11-29), which is now the primary rule.** The user saw the gq bank verification run on the laptop: 4 `objective_tool.py` processes at about 65 % CPU each for more than 6 minutes. Their words: "use kaggle cpu notebooks (which are unlimited) for heavy cpu related work as they offer 30gb ram with 4 cores. my local compute is only for quick light weight experimentations and things. heavy downloads and things should be also prohibited as the local system doesnt have a lot of storage too, but experimentation through kaggle kernels are lot faster and better". About 50 GB of disk is free.

**The design has two layers:**

- **Layer 1, "local is light" (Part A, primary).**
  - Heavy CPU work goes to Kaggle CPU kernels.
  - Every local job has a wall-clock budget, a CPU-seconds budget and a core budget, enforced in code.
  - Anything over budget is **refused locally**, with a pointer to the Kaggle route. It is never run silently.
  - Local downloads have a size cap and a free-disk check.
- **Layer 2, adaptive (Part B).** Within the light budget that is left, the active profile is the ceiling. A controller measures how much the *user* is using and lowers the harness below that ceiling.
  - Every action happens in cgroups and in code, never in a prompt.
  - CPU pressure only ever slows workers down.
  - Memory pressure stops admissions, then ends the youngest worker from a checkpoint and requeues it. A requeue is never counted as a failure.

**Implementation status (2026-11-29).** Implemented in `limits.rs`, `pressure.rs`, `adaptive.rs`, `objective.rs`, `objstep.rs`, `kjobs.rs`, `engine.rs`, `step.rs` and the app. The user decided that the profile caps the **whole harness** (§1.1). Where the code differs from the text below:
- **F11 (probed while implementing).** With swap off, a per-scope `MemoryHigh` at 92 % does not throttle-then-kill: a process that grows past it stalls in D state indefinitely (a 1 GB allocation in a 512 MiB scope hung for minutes; without `MemoryHigh` the child was OOM-killed at once and its parent saw 137). Scopes therefore carry no `MemoryHigh`; only the slice does, and the controller turns an M1 clamp that is still hit after 60 s into an eviction.
- **The mirror** keeps the evaluator's marker dirs (`sample_submission/`, `verifiers/`) plus `kickmix/`, not only `sample_submission/*`: the workers' smoke checks and the local `data_sha` read `verifiers/` and the simulator. It is held to the 200 MB cap (gq: 149 MB).
- **Deferred:** `hk verify --local --confirm` (the user's escape hatch; the local verify path is deleted instead), freezing helper scopes at C2 (`RuntimeMaxSec` is wall-clock, so a frozen helper would be killed; the slice quota throttles them), `ManagedOOMPreference=avoid` on the service unit, the `paper_mb` cap on research reads, the free-disk check before build dirs, a tool-result note after a CPU-seconds kill (it goes to the worker's `limits.txt` and the service log), and `hk limits test --adaptive` (one `#[ignore]` live eviction test exists).

---

# Part A: Local is light (primary rule)

## A1. Inventory of local compute and downloads (crates/harnessd, 2026-11-29)

Costs were measured where possible. The gq `events.jsonl` has three `verify_desktop` runs of **one artifact each: 80 s, 135 s and 1,682 s**, all with `workers = floor(profile cpus) = 4`. gq uses 149 MB in `data/` (the mirror: 41 files, 155 MB), 80 MB in `artifacts/` and 75 MB in `objective/`. The whole harness home is 563 MB.

### Compute

| # | Path | What runs | Typical cost | Class |
|---|---|---|---|---|
| 1 | `objective::verify_desktop` (`objective.rs:676`) → `run_tool(["verify"], scoped=true, 12 h)` with `desktop_workers()` (`:646`) = profile cores | The evaluator over each candidate: smoke, then full, then ≥ 8 audit salts | 80 s to 28 min **per artifact** at 4 cores. Multiple candidates scale it up. | **HEAVY → Kaggle** |
| 1a | called from `objstep::drive` "verify" (`objstep.rs:471-500`) for `desktop_tasks` (default `invsqrt, dfthcsos`, `model.rs:227`) | | | HEAVY |
| 1b | called from `objective::ingest` (`:1610`) for public artifacts of the desktop tasks | | 135 s and 1,682 s measured | HEAVY |
| 1c | called from `objective::reverify_bank` (`:961`) for desktop tasks after a `data_sha` drift | every banked artifact of a task | n × (above) | HEAVY |
| 2 | `run_tool(["extract"], unscoped, 1800 s)` in `ingest` (`:1575`) | unzips public outputs (≤ 300 MB) into per-task zips | seconds to a minute, IO-bound | moderate → Kaggle (the ingest kernel already does this) |
| 3 | `run_tool(["datasha"], unscoped, 600 s)` in `local_data_sha` (`:875`) | hashes the mirror | a few seconds for 155 MB | light, but **unscoped** |
| 4 | `run_tool(["sha"], unscoped, 900 s)` in `local_artifact` (`:1179`) | hashes one artifact | < 1 s to a few seconds | light, **unscoped** |
| 5 | `assemble_zip` (`:1201`): `python3` zipfile plus `run_tool` file-rule validation | zips the per-task champions, then validates them | seconds | light, **stays local** (validation must run on the exact upload bytes) |
| 6 | `mirror` (`:891`): `python3 -I -c zipfile.extractall` per downloaded file | unzips downloads | seconds | light, but see the download policy |
| 7 | `lint.rs:158`, `family.rs:201`, `context.rs:448`, `provenance.rs:250` | AST parsing of a solution (`python3 -I`) | < 1 s | light, **unscoped** (G29) |
| 8 | `research/analysis.rs:45` `analysis_run` (researcher tool) | `bwrap python3 -c <code>` on `work/_sample` | ≤ 90 s (`TIMEOUT`) | light by design, but **bwrap without a cgroup scope**: no CPU or memory cap at all |
| 9 | `bank::blend`, `twins::blend_value`, `rescore`, `accept`, `cv` | in-process Rust on holdout CSVs (hill-climb, bootstrap) | ms to seconds | light, in-process |
| 10 | Worker Bash: `_sample/run_local.py` (`step.rs:155`, `kit/run_local.py`) | the solution on a 256-row sample | seconds | light |
| 11 | Worker Bash: `_sample/run_local.py` for objective (`objstep.rs:89`, `kit/run_local_objective.py`) | the solution plus the evaluator on one task, `--mode smoke --workers 1` | smoke: tens of seconds. **`--mode full`: "many minutes" (the script's own docstring); `--workers N` is allowed** | light at smoke; **HEAVY at full or with workers > 1** |
| 12 | Worker Bash, GPU lanes (`lanes.rs:320`) `HK_DEVICE=cuda run_local.py` | a device check on a tiny sample | seconds | light |
| 13 | Worker Bash, anything the model writes (`nohup python … &`, `run_in_background`) | unbounded inside the worker scope (4 cores, 4 GB, 2 GB `work/`) | unbounded | **not budgeted today** |
| 14 | `research/read.rs:207` GROBID | a local docker container, only if the image already exists | 1–2 GB of JVM RAM while running | moderate. Count it as a helper; it is off unless the image is present. |
| 15 | `limits::canary` (`hk limits test`) | a 6 s CPU burn plus an over-cap allocation | about 10 s, user-initiated | exempt (explicit user command) |
| 16 | `py.rs` setup | `uv` installs cpython 3.13 into `py313/` | one-time, tens of MB | exempt (setup) |

### Downloads

| # | Where | What | Size today | Cap today |
|---|---|---|---|---|
| D1 | `objective::mirror` → `Kaggle::comp_download` (`kjobs.rs:937`, `competitions download -f`, one file at a time) | the competition data mirror (`data/comp/`) | gq: 155 MB, 41 files | `mirror_skips`: `dqi.kmb` (886 MB), `*.pdf`, any file > 400 MB. **No total cap and no free-disk check.** |
| D2 | `objstep::fetch_desktop` (`objstep.rs:311`) → `output_matching` | build-kernel candidate zips for desktop verification | about 0.3–8 MB each (gq bank) | `desktop_artifact_cap_mb` = 300, checked **before** download from the manifest ✓ |
| D3 | `objective::local_artifact` (`:1145`) → `output_matching` | a banked Kaggle-held artifact, for zip assembly | ≤ 76 MB (dqi) | 300 MB, but **checked after download** |
| D4 | `ingest` (`:1561`) → `output_matching(loose_pattern)` | public notebook outputs | MBs | 300 MB, **checked after download** (`kernels files` sizes are unreliable for public kernels, `kjobs.rs:920`) |
| D5 | `corpus::refresh_with` (`corpus.rs:374`) | top public submission files plus notebook code | small | `SUBS_CAP_BYTES` = 50 MB total ✓ |
| D6 | `Kaggle::collect` (`kjobs.rs:959`) with allow lists | `hk_result`, `hk_verify.json`, manifests, the split kernel's `hk_holdout_labels.csv`/samples (`step.rs:102`) | KBs to MBs. The holdout labels scale with the dataset size. | an allow list, but **no byte cap** |
| D7 | `kernel_pull_code` (`kjobs.rs:1372`) | notebook source | KBs | none needed |
| D8 | `research/read.rs` paper reads | arXiv HTML or PDF | MBs, cached globally | per-run read budgets, no byte cap |

## A2. Routing: heavy work goes to Kaggle CPU kernels

**Most of this exists already.** Tasks outside `desktop_tasks` (today: `dqi`) are verified in a Kaggle CPU kernel:

- `obj::kaggle_verify_cfg` + `kernel::assemble_verify` + `obj::harness_spec` build it (CPU, internet off, pinned docker image, `competition_sources = [comp]`, the build kernel attached as a `kernel_source`). This is in `objstep.rs:500-545`.
- It is pushed with `push_timed` under the session governor (`sessions.rs`: 4 CPU sessions by default, cross-process `flock`).
- `hk_verify.json`/`HK_RESULT` is collected, `doc_from_result` parses it, and `apply_results` banks from it.
- Re-verification has `push_reverify_kernel`/`collect_reverify`, and ingest has `push_ingest_kernel`/`collect_ingest`.

**So the P0 is mostly a routing switch plus closing four gaps:**

1. **`desktop_tasks` defaults to `[]`** (`model.rs:227`), and the gq `comp.json` is set to `"desktop_tasks": []`. Every verify then takes the existing Kaggle branch, with no new code path. `finish()` (`objstep.rs:631`) already records `kaggle:<build_kref>:hk_artifacts/<zip>` as the bank path for Kaggle-verified tasks.
2. **Kaggle verify workers = 4.** `kaggle_verify_cfg` sends `"workers": null` (`objective.rs:781`). Set it to the kernel's 4 cores, or to `os.cpu_count()` in the cell. A Kaggle CPU session has 4 cores and about 30 GB RAM, and CPU time has no weekly quota. The binding limits are concurrent sessions and the 12 h session cap (`VERIFY_KERNEL_TIMEOUT` = 6 h).
3. **Ingest of desktop tasks moves to the ingest kernel.** With `desk` empty, `ingest()` already chooses `snaps` for `kag_sources`. But it only pushes when `kaggle == true`; otherwise it prints "rerun with --kaggle" (`:1625-1630`). Make the Kaggle path the default everywhere ingest is called (`main.rs:1497`, `api/actions.rs:524`, the scheduled refresh) and drop the local `extract` + `verify_desktop` branch (`:1556-1621`).
4. **Re-verifying bank rows that are only held locally.** `push_reverify_kernel` skips any bank row whose `path` doesn't start with `kaggle:` (`:1059`). Today gq has **three** such rows (dfthcsos ×2, invsqrt ×1, from `hk-gq-e0001-build` and the public `ozertuu/…-sota-apex`). All three have a Kaggle origin in `source`.
   - Add a one-time, idempotent `rebase_bank_paths()` that rewrites such a row to `kaggle:<origin kref>:<file>`, where the origin kernel still serves the file.
   - The kernel checks the sha256 against the bank (the verify cell already compares `sha256`).
   - If a public author has replaced the output, the sha won't match. The row is then marked `local_only` and kept for zip assembly, but is never re-verified remotely. A drift re-verify for that row raises a user gate instead of running it locally.
   - There are no uploads: `datasets create` is not in the allow list (`kjobs.rs:245`), and that stays true.

**Concurrency.** The single verify lane (`verify_lane_busy`, `objstep.rs:340`) serialises verify, ingest and re-verify kernels. With every task on Kaggle, allow `verify_lanes = 2` (a new `ObjectiveCfg` field, default 1). The session governor still bounds the total: 2 build lanes + 2 verify ≤ 4 CPU sessions.

**What stays local (light, ≤ the budgets below):**
- zip assembly and the evaluator's file-rule validation, which must run on the exact upload bytes;
- the `sha` of downloaded artifacts;
- `datasha`, until drift detection moves to a kernel. `check_drift` already fingerprints the file listing without downloading.
- blend, rescore and acceptance (in-process Rust);
- lint, family and outline (AST);
- worker smoke checks.

**Latency cost:** about 1–3 min of queueing and boot per verify kernel, plus output collection. That is acceptable: the measured local verify took up to 28 min while hurting the user.

## A3. The deterministic "local is light" rule

**One table in code: `limits::LocalBudget`.** It is loaded from `limits.json` → `local` and hidden from the jail. Every local job declares a `JobClass`, and the budget is enforced by systemd and cgroups, not by the job.

| Class | Wall-clock | CPU-seconds | Cores | RAM | Examples |
|---|---|---|---|---|---|
| `Ast` | 30 s | 20 s | 1 | 512 MB | lint, family, outline, provenance |
| `Hash` | 120 s | 60 s | 1 | 512 MB | `sha`, `datasha` |
| `Assemble` | 300 s | 120 s | 1 | 1 GB | zip assembly and validation |
| `Analysis` | 90 s | 90 s | 1 | 1 GB | researcher `analysis_run` |
| `WorkerCheck` (each worker run, summed over the worker's children) | **5 min per Bash command** (`BASH_MAX_TIMEOUT_MS`) | **600 CPU-s per worker run**, claude's own CPU excluded | profile cores (the scope) | the profile | `run_local.py`, smoke checks, the model's own scripts |
| `Verify`, `Extract`, `Train` | none | none | none | none | **never local**: always routed to Kaggle |

**How each limit is enforced (all of them in code):**

- **Helpers.** `limits::wrap_job(class, …)` creates a helper scope in `hk.slice` (Part B) with these properties:
  - `RuntimeMaxSec=<wall>`. Verified here: a scope with `RuntimeMaxSec=2` running `sleep 6` was terminated (exit 143).
  - `CPUQuota=<cores>×100%`, `MemoryMax=<ram>`.
  - `prlimit --cpu=<cpu_s>`: RLIMIT_CPU sends SIGXCPU and then SIGKILL, applied per process; multiprocessing children inherit the limit.
  - The `choom`, `OOMPolicy=continue` and slice settings from Part B.

  All four unscoped `python3` call sites (#7), `run_tool` (#1–4), `analysis_run` (#8) and the mirror's unzip (#6) go through it.
- **The refusal rule.** `run_tool` takes the class. A class marked never-local (`Verify`, `Extract`, `Train`) **returns an error before spawning**: `"verify is not run locally (local is light): route it through the Kaggle verify kernel (objstep verify / reverify / ingest)"`. That makes the HEAVY rows #1/1a–1c/2 impossible to run locally by accident.
  - `HK_OBJ_NO_SCOPE` (`objective.rs:704`) is test-only today. It must not allow a local verify outside `cfg(test)`.
  - One escape hatch exists for the user: `hk verify --local --confirm`, recorded in `events.jsonl`. Agents can't reach it.
- **Over-budget is never silent.** When a helper is killed by `RuntimeMaxSec`, RLIMIT_CPU or its memory cap, the result names the budget and the Kaggle route, for example `"datasha exceeded the local Hash budget (120 s): run it in a kernel"`. It is logged to `events.jsonl` as `local_budget_exceeded`.
- **Worker checks.** The worker's scope already caps cores and RAM. Add:
  - **Wall-clock per command.** Pin `BASH_DEFAULT_TIMEOUT_MS=120000` and `BASH_MAX_TIMEOUT_MS=300000` in the worker's `settings.json` env (`engine.rs` `settings_json`). Today they aren't set, so the CLI defaults apply: 2 min default and up to 10 min on request ([env-vars](https://code.claude.com/docs/en/env-vars.md)). The model can't raise them because settings come from the harness (`--setting-sources`, checked by the fail-closed `init_check`).
  - **CPU-seconds per run.** The watchdog (`engine.rs:661`) reads the scope's `cpu.stat usage_usec` minus the claude process's own utime+stime (found by `comm` among `scope_pids`). Over `600 CPU-s`, it SIGKILLs every non-claude pid in the scope and records `local_budget_exceeded`. The next tool result tells the worker why, and that the full run belongs in the build kernel. This also covers `nohup …&` and background commands (#13), which neither the hook nor the Bash timeout sees.
  - **PreToolUse hook (`server.rs:1690`), an early refusal on top of the code limits.** It is not the enforcement itself. Deny `run_local.py … --mode full`/`--full` and `--workers N` with N > 1, with the reason: "local checks are smoke-only and use 1 worker; full verification runs on Kaggle after submit". `kit/run_local_objective.py` also drops `--mode full` and `--workers`. Defence in depth, matching the existing `sample_inspect` patterns in `tokens.rs:131`.
  - The brief (`objstep.rs:124`, `context.rs:651`, `limits::brief_line`) states the budgets as facts: "local checks: ≤ 5 min per command, ≤ 10 CPU-min per run". These are facts the code enforces, not rules the model has to remember.
- **Low default cores for helpers.** Helpers get 1 core, whatever the profile says. `desktop_workers()` is deleted together with the local verify.

## A4. Download and disk policy

**One gate for every download: `kjobs::local_download(kind, expected_bytes, dest)`.**

- **Size caps per kind** (in `limits.json` → `local`):
  - `comp_mirror_total_mb` = 200. gq's 155 MB fits.
  - `artifact_mb` = 100 per file (the gq bank's largest is 76 MB). Lowered from 300.
  - `public_output_mb` = 100 per source.
  - `kernel_output_mb` = 50 per collect.
  - `paper_mb` = 30.
- **Competition data over the mirror cap is never mirrored.** Kernels get it through `competition_sources`, as they already do. The mirror keeps only what local light jobs need: `sample_submission/*` for reference artifacts in zip assembly. The full mirror is no longer needed once verify runs on Kaggle.
- **A free-disk floor.** Before any download or kernel-output collection, `statvfs` on the harness home must show `free − expected ≥ max(10 GB, 10 % of the filesystem)`. With 50 GB free today that leaves room, and a filling disk fails closed with a notification. The same check runs before writing build dirs.
- **A home quota.** The harness home is held at ≤ 5 GB total (563 MB today). `retention.rs` already compresses and deletes by age. Add a size trigger: non-champion artifacts are evicted oldest first. They can be re-fetched (`kaggle:` origin) or re-verified remotely.
- **Enforced while downloading, not after.** `Kaggle::exec_with` runs the kaggle CLI under `prlimit --fsize=<cap>` (RLIMIT_FSIZE). A write past the cap fails with EFBIG/SIGXFSZ, so an oversized public output (D3, D4) can no longer fill the disk before the size check. Where the size is known up front, it is checked first:
  - the manifest's `zip_bytes`, as D2 already does;
  - `competitions files` sizes, for D1;
  - `kernels files` sizes for our own kernels, which are reliable.
- **Every download is logged** as `local_download {kind, bytes, dest}`, and the compute screen shows the home size next to free disk.

## A5. Order of work so the gq run can resume quickly

The gq run is paused (`state.json`: `paused: true, pause_reason: user`).

1. **Route verify to Kaggle (P0-A, about half a day).**
   - Set `desktop_tasks = []` (the default and gq's `comp.json`) and `workers = 4` in `kaggle_verify_cfg`.
   - Ingest defaults to the Kaggle path.
   - `rebase_bank_paths()` for the three local-only gq rows.
   - Test: `objstep` with a fake Kaggle (the existing `fake_kaggle` test helper, `objstep.rs:859`) proves no `verify_desktop` call happens for any task, and that a verify kernel is pushed and banked.
2. **Refuse local heavy work (P0-B).** `run_tool` takes a `JobClass`; `Verify`, `Extract` and `Train` error out before spawning. Add a safety test: there are no `verify_desktop` callers outside the opt-in user path and `cfg(test)`.
3. **Budgets (P0-C).** `wrap_job` with `RuntimeMaxSec`, the quota, `MemoryMax` and `prlimit --cpu` for every helper (#3–8). Pin `BASH_*_TIMEOUT_MS` in the worker settings, add the hook denial for `--mode full`/`--workers`, and the per-run CPU-seconds budget in the watchdog.
4. **Download cap (P0-D).** `local_download` with the per-kind caps, the free-disk floor and `prlimit --fsize` on the kaggle CLI. Slim the mirror to `sample_submission/*`.
5. **Resume gq.** Then continue with Part B: P0 items B1–B6 in §4.

---

# Part B: Adaptive layer (second layer)

Part B applies to what is left locally after Part A: claude CLI workers, their smoke checks and light helpers. Section numbers below are unchanged.

---

## 0. What the probes found on this machine (applies to both parts)

These facts were verified on 2026-11-29 (kernel 6.8.0-151, systemd 255, XFCE on lightdm/X11, Ryzen 7 4800H with 8 cores and 16 threads, 15.4 GB RAM, RTX 3050 4 GB, driver 595.99). They change the design, and three of them are bugs today.

| # | Finding | Consequence |
|---|---|---|
| F1 | **Bug.** The user manager's `DefaultOOMPolicy=stop`. In a test scope with `MemoryMax=128M`, a child python OOM caused systemd to **stop the whole scope** (exit 143). With `-p OOMPolicy=continue` the parent survived and saw exit 137. | Today, when a worker's local `python` hits the memory cap, systemd kills the **claude worker too**, and the result reads as `no_result`. The intended behaviour ("the OOM killer picks the largest process … rather than claude", `limits.rs:306`) never happens. |
| F2 | **Bug.** The memory cap applies per scope. The user's default is 4 GB, `CLAUDE_SLOTS=3` (`daemon.rs:45`), and helper scopes such as verify come on top, so the harness may use about 12 GB or more. At probe time, `MemAvailable` was **4.7 GB**, the user's apps used 10.7 GB, and the 2 GB swap was **100 % full**. | No aggregate cap exists. A few workers at their caps are enough to push the user's apps into OOM. This is the crash the user describes. |
| F3 | The user's terminal, Chrome, Claude Desktop and others run in `session-c2.scope`, which is **outside** `user@1000.service`. Worker scopes sit in `user@1000.service/app.slice`. | `CPUWeight=20` on scopes only competes with siblings inside `user@1000.service`. Against the terminal, user@1000.service has an equal 100:100 share. CPU weight alone does **not** protect a `make -j16` typed in the terminal. The quota and the non-harness CPU signal have to do that work. |
| F4 | `OOMScoreAdjust=` is **rejected** for scopes ("Unknown assignment"). `choom -n 1000 -- systemd-run --scope … bwrap …` gives 1000 inside the scope and inside bwrap. | Set the adjustment through the process itself, not as a unit property. Raising your own score needs no privilege. |
| F5 | Unprivileged PSI triggers: `/proc/pressure/*` (mode 0666) accepts `some 150000 2000000` but returns **EINVAL for a 1 s window**. `user@1000.service/memory.pressure` is root-owned and returns **EACCES**. User-owned slices such as `app.slice` and our own slice accept triggers. Every pressure file can be read. | Use 2 s windows (or multiples of 2 s). Register triggers on `/proc/pressure/*` and on our own slice. Poll the `session-*.scope` and `app.slice` pressure files with plain reads. |
| F6 | `systemctl --user set-property --runtime`, `freeze` and `thaw` each take **20–30 ms** wall-clock. All three work on a scope and on a user slice. `CPUWeight=idle` sets `cpu.idle=1`. In our own scopes, `memory.reclaim` and `cgroup.freeze` are owned by the user. | The actions are cheap enough to fire on state changes. They must never run on a timer. |
| F7 | The io controller is not delegated (user@ `DelegateControllers=cpu memory pids`), and the NVMe scheduler is `none`. | `ionice -c2 -n7` in `wrap()` has **no effect**, and `IOWeight=` is not available. IO can only be watched, not limited. |
| F8 | `systemd-oomd` is active. Ubuntu ships `user@.service.d/10-oomd-user-service-defaults.conf` with `ManagedOOMMemoryPressure=kill` and a 50 % limit, using the default 20 s duration. `-.slice` has `ManagedOOMSwap=auto`, so swap-based killing is off. | When user@1000.service's memory `full` pressure stays above 50 % for 20 s, oomd SIGKILLs the descendant cgroup with the most reclaim activity. That cgroup could be Chrome, Claude Desktop, or one of our workers, and nothing gets a checkpoint. The controller must act long before that. |
| F9 | The dGPU's `/sys/bus/pci/devices/0000:01:00.0/power/runtime_status` is `suspended`, with fine-grained RTD3. `nvidia-smi` takes about 70 ms and **wakes the GPU**. | Read `runtime_status` first, which costs nothing. Call nvidia-smi only when the GPU is already awake or a GPU-enabled worker is running. The current watchdog runs nvidia-smi every 15 s per worker, even when the GPU is off (`engine.rs:705`). On battery, that keeps the dGPU powered. |
| F10 | Claude CLI 2.1.330 used 235–413 MB RSS per process here. logind `IdleHint` is not maintained on this X11/XFCE session (`IdleHint=no`, `IdleSinceHint=0`). | Use about 0.6 GB per worker as the starting estimate and learn the real figure from `memory.peak`. Interactivity can't be read from logind, so the design relies on CPU and pressure signals. |

---

## 1. Design

### 1.1 One slice for the whole harness

All worker and helper scopes move into one user slice: `hk.slice`, or `hkx-<instance>.slice` for a test instance. The slice is created by passing `--slice=` to `systemd-run --user --scope` in `limits::wrap`. This gives:

- **One aggregate cap** (fixes F2). The slice gets `MemoryMax` = the profile's total, plus a dynamic `MemoryHigh`. Each scope keeps its own per-worker caps, so a single worker can still use the whole profile when it runs alone.
- **One place for CPU levers:** `CPUWeight=idle` and `CPUQuota` on the slice.
- **One read for harness usage:** `hk.slice/cpu.stat` and `memory.current`. Today the service reads each scope separately through systemctl.
- **One pressure file for our own stall:** `hk.slice/memory.pressure`, which we can attach a trigger to (F5).

Scope properties change in `limits::scope_props`:

- add `OOMPolicy=continue` (fixes F1);
- keep `MemoryHigh` at 92 % of `MemoryMax`, `MemorySwapMax=0` and `TasksMax`;
- keep `CPUWeight=20`. It is harmless, and it still helps against Chrome and Claude Desktop scopes inside app.slice.

`wrap()` inserts `choom -n 1000 --` after `systemd-run … --`, so every process in the jail has `oom_score_adj=1000` (F4). `verify()` reads `/proc/<pid>/oom_score_adj` for one scope pid and fails closed unless it is 1000.

**`memory.oom.group` stays 0.** Inside a scope, the OOM killer should take the runaway python process and leave claude alive, so it can report the failure. Global OOM victims are already chosen by `oom_score_adj=1000`. Setting `OOMPolicy=kill` (oom.group=1) would kill the whole worker over a child's OOM, which is the opposite of what we want.

**Decision for the user (semantics).** Does "4 cores, 4 GB" mean the whole harness, or each worker? The recommendation is the **whole harness**: the slice gets the profile, and each scope also gets the profile as its own cap. Keeping it per worker would make the slice 3× the profile, which leaves F2 open. The brief line changes to "up to N cores, M GB, shared by all local workers".

### 1.2 Sampler (in the service; nearly free)

A new module `crates/harnessd/src/pressure.rs` turns a handful of small file reads into one `Sample`:

| Signal | Source | Notes |
|---|---|---|
| `mem_avail` | `/proc/meminfo` `MemAvailable`, plus `SwapFree` | The primary memory signal. It is in bytes and needs no smoothing. |
| `user_mem_psi` | `some`/`full` `total=` deltas and `avg10`, from `user-<uid>.slice/session-*.scope/memory.pressure` and `user@<uid>.service/app.slice/memory.pressure` (take the max) | **The stall the user actually feels.** It excludes our own throttling (see P3). |
| `host_mem_psi` | `/proc/pressure/memory` | Used as the trigger and as a backstop. |
| `hk_mem`, `hk_peak` | `hk.slice/memory.current`, and each scope's `memory.peak` at exit | Admission estimates are learned from `memory.peak`. |
| `user_cores` | Δ`/proc/stat` busy jiffies − Δ`hk.slice/cpu.stat usage_usec`, in logical CPUs | Non-harness CPU. It is correct whatever the cgroup layout (F3). |
| `user_cpu_psi` | `cpu.pressure` of the session scope and app.slice | Used for "your apps are waiting for CPU". |
| `io_psi` | `/proc/pressure/io` | Monitored only (F7). It holds admissions and never evicts. |
| `gpu` | `runtime_status`. Only if the GPU is `active`: `nvidia-smi --query-gpu=memory.used,memory.total` and `--query-compute-apps=pid,used_memory` | `user_vram` = total used − VRAM of pids inside `hk.slice`. |
| `on_ac` | the existing `limits::on_battery` | |

Roots come from `HK_PROC_ROOT` and `HK_CGROUP_ROOT`, following the existing `HK_POWER_SUPPLY` pattern, so tests can point them at fixture directories.

**Cadence (minimal overhead):**

- **Idle** (no hk scopes, nothing waiting for admission): the task parks on a `Notify`. No ticks, no open fds, no wake-ups.
- **Active:** two PSI triggers are registered on `/proc/pressure/memory`: `some 100000 2000000` and `full 50000 2000000`, each with its own fd (F5). They are polled through `tokio::io::unix::AsyncFd` with `Interest::PRIORITY`. On top of that, a **2 s tick** reads about 8 files, roughly 100 µs of CPU. The trigger catches a sudden spike within about 100 ms of the window filling, and the tick does the rest.
- **GPU:** every 15 s, and only when a GPU-enabled worker is running. On battery, or when the profile has the GPU off, nvidia-smi is never called, because the jail has no GPU device nodes anyway.
- **Admission:** a `sample_now()` before every spawn.

Use PSI `total` deltas over our own interval rather than `avg10` alone. `avg10` is a 10 s exponential average updated every 2 s, so it lags a sudden spike by several seconds.

### 1.3 Controller

A new module `crates/harnessd/src/adaptive.rs` holds two pieces:

- A **pure** `decide(&CtlState, &Sample, &Profile, now) -> (CtlState, Vec<Action>)`. All thresholds, hysteresis, cooldowns and floors live here and are unit-tested.
- An **actuator** (`trait Actuate`) that performs the actions: `systemctl --user set-property --runtime`, `freeze`/`thaw`, writes to `memory.reclaim`, and eviction requests. Tests use a fake actuator that records the calls.

There are two independent ladders, one for CPU and one for memory, plus a GPU rule. The effective state is the stricter of the two ladders. Defaults below are for this laptop and are configurable in `limits.json` → `adaptive` (§1.7).

#### CPU ladder (slows workers down, never kills)

| Level | Enter | Action | Leave (hysteresis) |
|---|---|---|---|
| **C0 normal** | n/a | The slice gets `CPUWeight=idle` **all the time** (tier 1, so it never flaps). Workers only lose CPU when someone else wants it, and Chrome or Claude Desktop inside user@ always win. | n/a |
| **C1 busy** | `user_cores ≥ 4` (25 % of 16) for 2 samples, or `user_cpu_psi some avg10 ≥ 20 %` | Slice `CPUQuota` = clamp(16 − user_cores − 2, 1, profile), rounded to 0.5 core. It is re-applied at most every 30 s, and only when the value changes by at least 1 core. **No new helper scopes.** Claude workers are still admitted. | `user_cores < 2` and psi < 5 % for 30 s |
| **C2 heavy** | `user_cores ≥ 8`, or psi ≥ 40 %, for 10 s | Quota = max(1, 16 − user_cores − 2). **Hold all admissions.** Freeze **helper** scopes (scoring, verify, `run_local`): they have no network stream, and their harness-side timeout is paused (§1.5). | below the C1 entry for 30 s |
| **C3 saturated** | `user_cores ≥ 14`, or psi ≥ 60 %, for 20 s | Slice quota at the floor of **1.0 core total**, so the CLIs stay alive. Claude scopes are **not** frozen (§1.5). | below the C2 entry for 30 s |

Recovery goes one level down at a time, and each step needs 30 s of calm. The quota climbs by 2 cores per step until it reaches the profile.

Freezing a CPU-heavy claude worker adds little. Its Node process sits near 0 % CPU while it waits on the API, and the CPU-heavy part is its Bash child, which the quota already throttles.

#### Memory ladder (the crash guard)

Let `R` = `reserve_gb`, the headroom always left to the user. The default is 2.0 GB, about 13 % of RAM.

| Level | Enter | Action | Leave |
|---|---|---|---|
| **M0 normal** | n/a | Slice `MemoryHigh` = `B`, the dynamic budget: `clamp(hk_mem + mem_avail − R, hk_mem + 256 MiB, profile_total)`. It is re-applied only when `B` moves by at least 256 MiB, at most every 10 s. Slice `MemoryMax` = `profile_total`. | n/a |
| **M1 tight** | `mem_avail < R + 1 GB` (3 GB), or `user_mem_psi some ≥ 5 %` (Δtotal ≥ 100 ms per 2 s) | **Hold admissions.** Clamp growth: slice `MemoryHigh = hk_mem + 256 MiB`. Write `memory.reclaim` on each worker scope for 25 % of its `file` pages (from `memory.stat`). With swap off this drops only page cache, such as datasets python has read, and costs the workers nothing. | `mem_avail ≥ R + 1.5 GB` and psi < 1 % for 60 s |
| **M2 critical** | `mem_avail < R`, or `user full ≥ 2 %` for 2 samples, or `user some ≥ 15 %` | **Evict one worker** (§1.4). Then a 20 s cooldown before the next eviction, so reclaim can settle. Re-evaluate after the cooldown. | back to M1 rules |
| **M3 emergency** | `mem_avail < 0.75 GB`, or `user full ≥ 10 %`, or the host `full` trigger fires twice in 4 s | Evict **all** local work at once, helpers first, with no cooldown. | back to M1 rules |

For comparison: systemd-oomd acts at 50 % `full` for 20 s on user@ (F8). earlyoom's default acts at about 10 % available plus 10 % free swap, roughly 1.5 GB here. M2 (2 GB available, 2 % full) acts before both, and before the kernel OOM killer.

**MemoryMax is never lowered below current use + 256 MiB.** The existing `soft_mem_gb` rule is kept and also applied to the slice. Lowering MemoryMax under the working set is what turns a squeeze into an OOM kill. `MemoryHigh` is the squeeze, and eviction is what actually frees memory.

#### GPU rule

- `vram_cap_eff` = min(profile cap, total − user_vram − 512 MiB).
- If `user_vram ≥ 512 MiB` for 2 GPU samples: new admissions get **`gpu=false`**, so the jail has no GPU nodes. This is deterministic and visible in the brief.
- If a running worker's VRAM exceeds `vram_cap_eff` **because the user's use rose**: evict that worker with requeue, reason "GPU needed by you". **Don't** kill only its GPU child. That would hand the worker a fake bug to debug, and spend a debug round on it.
- If a worker exceeds its **profile** VRAM cap: that is the worker's own fault, so keep today's behaviour (kill the GPU processes, `engine.rs:707-718`).
- Running out of VRAM can crash the *user's* program (a CUDA OOM in their game or notebook), so this rule matters as much as the RAM rule.

#### Admission (tier 3)

`adaptive::admit(kind, est_bytes).await` runs inside `daemon::acquire_slot` after the semaphore permit and before the slot file. It waits while any of these hold:

- the memory level ≥ M1;
- the CPU level ≥ C2 (or ≥ C1 for helpers);
- `mem_avail − R < est`;
- a slow start is in force: at most **1 admission per 60 s** after any eviction, and at most 1 per 10 s otherwise.

`est` is the p90 of the `memory.peak` of past workers of that role, starting at 0.6 GB. It waits on a `watch` channel, so it wakes on a state change and never polls. It honours `daemon::stopping()`.

**Flap guards:**

- Each eviction in the last 10 min raises the admission threshold by 1 GB, decaying.
- More than 3 evictions in an hour switches to **hold-only** for 10 min, and the user gets one notification.

### 1.4 Eviction = freeze → checkpoint → kill → requeue (tier 5)

Freezing is the right *first step* of an eviction, not a long-term state:

1. `systemctl --user freeze <scope>`. Growth stops in under 30 ms.
2. Mark the worker `preempted = Some(reason)` through a shared flag, the same mechanism as `limit_kill` in `engine.rs:808`.
3. The engine sees the flag, runs `kill_tree` and `limits::stop` (systemd thaws a unit before stopping it), and returns `WorkerOutcome { subtype: "preempted", preempted: Some(..) }`.
4. `step.rs` handles it like the G23 usage-limit path (`step.rs:891`): `WorkerEnd::Interrupted("paused: you needed the memory (1.6 GB free)")`. Before that, it calls `checkpoint::write`, which already mines the transcript on the harness side (`checkpoint.rs`), so the worker doesn't need to be alive for it. It is **not a failure**, uses **no debug round**, and doesn't touch `wc.loops`.
5. The idea goes back on the queue. Its next run resumes through `checkpoint::should_resume` (still cheap if under 50 min old and under 40k tokens), or restarts fresh from the checkpoint.

**Victim order:**

1. Helper scopes, which are cheap to rerun.
2. A scope that grew by ≥ 512 MiB in the last 60 s. It is the cause, so evicting the youngest instead would not help.
3. The youngest claude worker, which has the least sunk work.

Ties go to the one with the largest `memory.current`. Kaggle kernels are never touched. A worker that is waiting on a kernel doesn't hold a slot (`step.rs:870`).

### 1.5 Is freezing a claude worker safe? Mostly no; here is the rule

These are the reasons not to freeze a claude worker for longer than a few seconds:

- **Stream watchdogs.** The CLI aborts a stream that goes quiet. On the direct API, the byte-level watchdog fires after **180 s** and the event-level watchdog after **300 s**. A stall before headers is covered by `API_TIMEOUT_MS`, default 600 s ([network-config](https://code.claude.com/docs/en/network-config.md#streaming-idle-watchdogs), [env-vars](https://code.claude.com/docs/en/env-vars.md)). Node timers use the monotonic clock, which keeps running while a process is frozen. On thaw, the timers phase runs before the poll phase, so the watchdog fires before the bytes waiting in the socket buffer are read. A freeze longer than about 170 s mid-stream therefore means an aborted request, and the CLI retries or ends the turn.
- **Server side.** While the process is frozen the kernel still ACKs, but the receive window fills up and the server's writes stall. What Anthropic's edge does with a stalled stream is not documented. Treat any freeze longer than about 60 s as a likely dropped stream.
- **The Bash tool's 2 min timeout** (`BASH_DEFAULT_TIMEOUT_MS`) is wall-clock. A tool command frozen past it is killed as timed out on thaw, which hands the worker a fake failure.
- **The harness's own deadline** (`spec.timeout`, `engine.rs:802`) and the 15 s watchdog are wall-clock too.
- **It frees no memory.** With swap off, frozen anonymous pages stay resident.

**The rule:**

- Claude scopes are frozen **only** as step 1 of an eviction, for milliseconds.
- Helper scopes (python, with no network) may be frozen for up to `helper_freeze_max_s` (600 s). Their `tokio::time::timeout` is replaced with a pausable deadline, extended by the frozen time. After 600 s they are evicted and rerun.
- The freeze state is held only in memory. On a service restart, `stop_stale_scopes` stops orphaned scopes, and systemd thaws a unit before stopping it, so a crash can't leave a scope frozen. If the service is alive but hung, `WatchdogSec=120` (`service.rs:133`) takes care of it.

**Deadline extension:** when a worker spends time at C2 or C3, its `deadline` is extended by 50 % of that time, capped at +30 min. A throttled worker then doesn't time out because the user was busy.

### 1.6 Interplay

- **Profiles, windows, battery and overrides.** `limits::active_now` stays the single source of the **ceiling**. The controller computes `effective = min(ceiling, dynamic)` on every axis, and dynamic adjustment never goes above the ceiling.
  - When a window closes, or the laptop goes onto battery, the ceiling drops and the controller applies it at its next tick, with the MemoryMax floor rule above. This retires the per-worker profile code in `engine.rs:676-700`.
  - With the profile ceiling on the slice, a lower window cap that sits below current use becomes "hold, clamp growth, and evict if needed", never an OOM. This closes G29.
- **Kaggle kernels:** unaffected. kjobs polling and pushes continue. Only local scopes are throttled.
- **Usage governor:** a preempted worker costs a restart, mostly cache reads. The flap guards limit this to about 3 per hour, and a hold-only period follows.
- **The `hk limits` override for 2 h** stays a ceiling. An explicit `adaptive.enabled=false` is a raise (it allows more compute), so it needs the same Slack/app confirmation as other raises (`limits::is_raise`).
- **oomd.** We act at a much lower pressure than oomd does, so in practice it never fires. If it fires anyway, it kills a scope with no checkpoint. The worker then ends as `no_result`, and `memory.events` of the scope shows `oom_kill`. Classify that as preempted and requeue it, instead of treating it as a worker failure.

### 1.7 Config (`limits.json`, hidden from the jail)

```json
"adaptive": {
  "enabled": true,
  "reserve_gb": 2.0, "tight_gb": 3.0, "emergency_gb": 0.75,
  "busy_cores": 4, "heavy_cores": 8, "saturated_cores": 14, "cpu_floor": 1.0,
  "vram_reserve_mb": 512, "helper_freeze_max_s": 600
}
```

Validation: `emergency < reserve < tight` ≤ total RAM, and `cpu_floor` ≥ 0.5. Older files with no `adaptive` block get the defaults (`#[serde(default)]`).

---

## 2. Pitfalls (with sources)

1. **PSI availability.** The kernel can be built with `CONFIG_PSI_DEFAULT_DISABLED`, in which case PSI needs `psi=1` at boot; it is on here.
   - Unprivileged triggers need windows that are multiples of 2 s. The kernel accepts windows from 500 ms to 10 s and sends at most one event per window. Each trigger needs its own fd, and a second write to the same fd returns EBUSY ([kernel PSI doc](https://docs.kernel.org/accounting/psi.html)). EINVAL for a 1 s window was verified here.
   - Fallback: if opening a trigger fails, keep the 2 s tick and log it once. If `/proc/pressure` is missing, run on `MemAvailable` and CPU deltas alone, and say so in `hk limits test`.
2. **Permissions for user scopes.** We may write only what the user manager delegates (cpu, memory, pids) through `systemctl --user set-property`. There's no io controller (F7).
   - `user@1000.service`'s own files are root-owned: no triggers there, and no way to lower its weight against `session-c2.scope` (F3).
   - The kernel doc says a delegatee should not write resource-control files that belong to the parent ([cgroup-v2, Delegation](https://docs.kernel.org/admin-guide/cgroup-v2.html)). We only touch our own slice and scopes, and we go through systemd, except for the stateless `memory.reclaim` and `memory.stat` reads.
   - **Always pass `--runtime`.** Without it, `set-property` persists into `~/.config/systemd/user.control/`, which would be a persistent config change.
3. **set-property latency and garbage collection.** Each call forks `systemctl` and costs 20–30 ms (F6), so actions are fired on transitions only.
   - A transient slice is garbage-collected once it's empty, and its runtime properties go with it. Re-apply the slice properties whenever the first scope starts (inside `admit()`).
4. **Our own throttling shows up as pressure.** `memory.high` throttling counts as memory stall in PSI, both for the cgroup and for the host. Deciding on host PSI alone creates a feedback loop: we squeeze, host PSI rises, and we evict.
   - Fix: decide on **user-side** PSI (the session scope and app.slice) and on `MemAvailable`. Use host PSI only as a wake-up trigger.
   - A clamp that is too tight also stalls Node. memory.high throttling sleeps the allocating task, up to about 2 s per pass, which can trip the CLI's watchdogs. Keep the growth clamp at the current level plus 256 MiB, and keep it short: M1 → M2 → evict.
5. **MemorySwapMax=0 shifts swapping onto the user.** Worker anon pages can't be swapped, so under host pressure the kernel swaps the *user's* apps instead. Swap was full at probe time.
   - This is why eviction, not squeezing, is the main memory action, and why `R` is reserved up front.
   - Optional P2: give workers a small swap allowance so the cold Node heap of a CLI waiting on the API can be swapped. Measure it first.
6. **Frozen network connections.** See §1.5. The CLI's watchdogs (180/300 s) and the Bash tool's 2 min timeout are wall-clock, and the server's behaviour on a stalled stream is unknown.
   - A frozen task can still be killed by a fatal signal, and `cgroup.events` reports `frozen 1` once the freeze is complete ([cgroup-v2](https://docs.kernel.org/admin-guide/cgroup-v2.html)). That is what makes freeze → kill reliable.
7. **NVML and nvidia-smi wake the dGPU** on RTD3 laptops ([NVIDIA RTD3 README](https://download.nvidia.com/XFree86/Linux-x86_64/575.64/README/dynamicpowermanagement.html), [forum: nvidia-smi keeps GPU awake](https://forums.developer.nvidia.com/t/nvidia-smi-keeps-gpu-awake-with-on-demand-prime-profile/200641), [KDE bug 505300](https://bugs.kde.org/show_bug.cgi?id=505300)). Holding an NVML handle open probably keeps the GPU from suspending.
   - Gate every query on `power/runtime_status` (F9) and spawn `nvidia-smi` on demand. Don't link NVML.
   - Per-process `used_memory` misses graphics-only clients, so compute user VRAM as total used minus the harness's VRAM.
   - Workers run inside a bwrap pid namespace, while nvidia-smi reports host pids. Match against `hk.slice` `cgroup.procs` read from the host, as `engine.rs:704` already does.
8. **systemd-oomd's choice of victim** ([systemd-oomd(8)](https://www.freedesktop.org/software/systemd/man/253/systemd-oomd.service.html)): only leaf cgroups (or cgroups with oom.group=1) under the monitored unit are candidates, and the pressure rule kills the one with the highest reclaim rate. Our squeezed scopes would score high, but they would die without a checkpoint. Hence the earlier thresholds.
   - `ManagedOOMPreference=avoid` is honoured for descendants of user@ when the owner matches ([systemd.resource-control(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html)). P1: set it on the harness's **own** service unit (`service.rs:129`), so oomd takes workers before the supervisor. That is a property of our own unit, not a system setting.
9. **Claude CLI memory.** It measured 235–413 MB here. The official docs warn when the heap passes 2.5 GB ([troubleshooting](https://code.claude.com/docs/en/troubleshooting)), and leak reports describe 3–20+ GB growth ([example](https://claudeissues.com/issue/21403-bug-memory-leak-causing-oom-kill-on-linux-15-17gb-memory-consumption), [example](https://claudeissues.com/issue/17650-bug-memory-leak-claude-code-consumes-3gb-ram-within-seconds-of-startup)).
   - The per-scope cap is the guard against a leaking CLI. With F1 fixed, a CLI that hits its own cap is the largest process in its scope and gets OOM-killed. Classify that from `memory.events oom_kill` as `limit_exceeded: memory (claude)` and requeue it once from a checkpoint.
   - Learn the admission estimate from `memory.peak` rather than hard-coding it.
10. **Layout assumptions.** F3 is specific to XFCE/lightdm. On GNOME/systemd sessions, apps live in `app.slice`, where `CPUWeight=idle` alone works well.
    - The non-harness CPU signal (`/proc/stat` minus `hk.slice`) works on both layouts, so make it the primary CPU signal.
    - Discover the session scopes by listing `user-<uid>.slice/session-*.scope`; don't hard-code `c2`.
11. **earlyoom, as reference only.** It polls `MemAvailable` and `SwapFree` (default 10 %/10 %) and kills by the highest `oom_score` ([README](https://github.com/rfjakob/earlyoom)). Our `oom_score_adj=1000` would also make workers its first choice if the user ever installs it. We don't copy its polling-and-SIGTERM model, because we have checkpoints and requeues.

---

## 3. Files, functions, logs and tests

### 3.1 Code changes

| File | Change |
|---|---|
| `crates/harnessd/src/limits.rs` | `scope_props`: add `OOMPolicy=continue`. `wrap`: add `--slice=<paths::hk_slice()>` and `choom -n 1000 --`. Remove `ionice`, or keep it documented as a no-op on this machine. `verify`: read back `oom_score_adj` and the slice. New `slice_props(&Effective)`, `apply_slice`, `freeze`, `thaw`, `reclaim_file(cg, bytes)`, `mem_events(cg)`. `LimitsCfg.adaptive: Adaptive` with `validate`. `brief_line` says "up to … shared". Add a `canary` step showing that a child OOM leaves the parent alive (F1). |
| `crates/harnessd/src/paths.rs` | `hk_slice()`: `hk.slice` or `hkx-<i>.slice`. |
| **new** `crates/harnessd/src/pressure.rs` | `Sample`, `read_sample(&Roots)`, parsers (`parse_psi`, `parse_meminfo`, `parse_proc_stat`, `parse_cpu_stat`), `PsiTrigger` (AsyncFd, POLLPRI), `gpu_sample()` with the runtime_status gate. |
| **new** `crates/harnessd/src/adaptive.rs` | `CtlState`, `decide()` (pure), `trait Actuate` with `SystemdActuator`, `Registry` (scope → role, kind {Claude, Helper}, start time, preempt flag), `admit()`, `status() -> AdaptiveStatus`, and `task()`. |
| `crates/harnessd/src/serve.rs` | Spawn `adaptive::task` next to `clock_task` and the other tasks (`serve.rs:1167`). `stop_stale_scopes` also stops the slice if it's empty. |
| `crates/harnessd/src/daemon.rs` | `acquire_slot` (`:94`): `adaptive::admit(Kind::Claude, est).await` after the permit, and again on each 30 s retry. `slots_in_use` also reports how many slots are admitted. |
| `crates/harnessd/src/engine.rs` | `run_worker_inner`: register the scope with the controller, and add a `preempted` flag next to `limit_kill`. `WorkerOutcome.preempted: Option<String>`, subtype `preempted`. A pausable deadline extended by throttled time. `watchdog` (`:661`): drop the profile live-apply (the controller owns it); take the VRAM cap from the controller's effective limits; call nvidia-smi only when the GPU is allowed **and** `runtime_status != suspended`. Classify `oom_kill` from `memory.events`. |
| `crates/harnessd/src/step.rs` | Around `:891`: `wo.preempted`, then `checkpoint::write` and `WorkerEnd::Interrupted(reason)`, with no debug round and no loop count. |
| `crates/harnessd/src/objstep.rs:186`, `research/lane.rs:299`, `kickoff.rs` worker calls | Treat `preempted` like `usage_limited`: interrupted, not failed. |
| `crates/harnessd/src/objective.rs:623` `run_tool` | Register as `Kind::Helper` and admit first. Use a pausable timeout so a freeze doesn't count against it. |
| `family.rs:201`, `lint.rs:158`, `context.rs:448`, `provenance.rs:250` | Run their `python3` through `limits::wrap` as a helper scope (G29 remainder). These are small AST jobs, so it costs about 25 ms each. |
| `crates/harnessd/src/service.rs:129` | `ManagedOOMPreference=avoid` on the harness's own unit (P1). |
| `crates/harnessd/src/api/actions.rs:605` `limits_status` | Read the slice once instead of one systemctl call per scope. Include `adaptive::status()`. |
| `crates/hk-proto/src/lib.rs:2800` | `LimitsStatus.adaptive: Option<AdaptiveStatus>`, with `{cpu_level, mem_level, gpu_held, reason, since, effective: Limits, ceiling_name, user_cores, mem_avail_gb, user_mem_psi, held_admissions, evictions_1h, frozen: Vec<String>}`. A push event `limits.adaptive` (next to `LIMITS_CHANGED`, `:240`), sent on transitions only. |
| `crates/hk-app/src/ui/compute_view.rs` `meters()` (`:120`) | A banner line and effective-vs-ceiling bars (see 3.2). Effective caps are drawn as a marker on the existing `bar(.., mark)`. |
| `crates/harnessd/src/main.rs:1557/1619`, `slackcmd.rs:629` | `hk limits` and `/hk limits` print the adaptive line. |
| `crates/harnessd/src/safety_tests.rs` | New invariants (3.3). |
| `docs/architecture.md` §9.1, `docs/readiness-audit.md` G29 | Point to this doc. |

### 3.2 Logs and notifications

- **`~/.hk/compute.jsonl`.** One row per **transition**, never one per sample: `{ts, from:{cpu,mem,gpu}, to, reason, sample:{mem_avail, user_cores, psi…}, actions:[…]}`. It is capped at 5 MB and rotated.
- **Worker `limits.txt`** (existing `note()`): one line when its scope or slice limits change or when it is preempted, for example `14:02:11 preempted: 1.6 GB free (< 2.0 reserve); checkpoint e0012/r2; requeued`.
- **Comp `events.jsonl`:** `worker_preempted {exp, reason, freed_gb}`, which the auditor and the app can see.
- **App compute screen**, one banner line chosen by priority:
  - "**Throttled: you're busy.** Workers yield CPU (you: 9.1 of 16 cores; harness 1.5 of 4)."
  - "**Holding new local work:** 2.6 GB RAM free (needs 3.0)."
  - "**Paused e0012 to free memory.** Requeued, it will resume automatically."
  - "**GPU in use by you.** New local runs start without GPU."
  - When the controller is idle, nothing is shown.
- **Slack:** only for an eviction ("Paused 1 local worker so your apps had memory (1.6 GB free). It resumes automatically."), for a hold longer than 30 min, and for the hold-only guard. At most one per hour, folded into the outbox and respecting `notify::quiet_now()`. A yield or a quota change is **never** notified.

### 3.3 Tests

**Unit tests (pure, fast):**
- `pressure::parse_*` against captured fixtures from this machine, including a line with `full` absent (older kernels) and malformed lines.
- `decide()`, table-driven:
  - **Hysteresis:** a signal oscillating ±5 % around a threshold for 5 min gives ≤ 1 transition.
  - **Cooldowns:** M2 evicts once, then waits 20 s.
  - **Ceiling:** the effective value is never above the profile on any axis, across random samples (proptest-style loop).
  - **Floors:** slice `MemoryMax` is never below current + 256 MiB, and the CPU quota is never below `cpu_floor`.
  - **Recovery:** steps down one level per 30 s, and the quota climbs 2 cores per step.
  - **Victim order:** helpers, then a fast grower, then the youngest.
  - **Flap guard:** 4 evictions in an hour switch to hold-only.
  - **Battery:** a mid-pressure switch to battery lowers the ceiling, and `effective = min`.
  - **Kaggle:** no action ever targets a non-local job.
  - **GPU:** user VRAM ≥ 512 MiB means the next admission has `gpu=false`; a rise in user VRAM evicts with the "GPU needed by you" reason rather than killing a pid.
- `admit()` blocks while the level is ≥ M1, wakes on the `watch` change, and honours `stopping()`.
- `step.rs`: `preempted` maps to `Interrupted`, with no debug round and `wc.loops` unchanged, and a checkpoint is written.

**Simulated-pressure test** (`adaptive::tests::scripted_user_burst`, runs in CI with no root and no real pressure):
- A tempdir is laid out as `HK_PROC_ROOT` and `HK_CGROUP_ROOT`, holding `pressure/*`, `meminfo`, `stat`, `hk.slice/{cpu.stat,memory.current,memory.stat}` and `session-c2.scope/memory.pressure`.
- A script rewrites the files over 40 virtual ticks:
  - the user starts a 12-thread compile;
  - then opens an app that takes 3 GB;
  - one worker's memory grows by 700 MiB;
  - everything clears.
- A fake `Actuate` records the calls. Assert this exact sequence:
  - `CPUWeight=idle` at start;
  - quota 4 → 2 → 1;
  - admissions held;
  - growth clamp and reclaim;
  - one eviction of the fast grower with `Interrupted`;
  - a 20 s cooldown;
  - stepwise recovery back to the profile;
  - 1 admission per 60 s afterwards.

**Live tests** (`#[ignore]`, run through `hk limits test --adaptive`):
- They start real scopes in `hkx-test.slice`. They never create real memory pressure on the user's laptop. Instead they set `reserve_gb` to the current `MemAvailable` + 0.2 GB, so the controller *believes* memory is tight.
- Check that:
  - a real `systemctl freeze` and kill happens;
  - a `sleep` worker is requeued;
  - the slice properties read back from `/sys/fs/cgroup`.
- For CPU, a 4-core burn runs in a separate unscoped process (it counts as "the user"). Assert that the slice quota drops within 2 ticks and that the hk scope's `cpu.stat` rate follows it.
- Assert `oom_score_adj` is 1000 inside bwrap.
- Assert that a child OOM leaves the parent alive (the F1 regression).

**`safety_tests.rs` invariants:**
- `scope_props` contains `OOMPolicy=continue`;
- `wrap` contains `--slice=` and `choom -n 1000`;
- every `python3` spawn in harnessd outside tests goes through `limits::wrap` (a grep-style test over the sources, like the existing ones).

---

## 4. Priorities (both layers)

**P0, Part A: local is light (do this first; it unblocks gq).** See §A5 for the order.
- A. Verify, ingest and re-verify move to Kaggle CPU kernels (`desktop_tasks = []`, workers = 4, Kaggle ingest by default, `rebase_bank_paths`).
- B. `JobClass` refusal in `run_tool`.
- C. Per-class budgets via `wrap_job`, the worker Bash timeouts, the hook denial and the CPU-seconds watchdog.
- D. The download gate: caps, free-disk floor, `prlimit --fsize`, a slim mirror.

**Tests for Part A:**
- `objstep` with a fake Kaggle never calls `verify_desktop`.
- `run_tool(Verify)` errors before spawning.
- A helper over `RuntimeMaxSec` or RLIMIT_CPU is reported as `local_budget_exceeded` with the Kaggle pointer.
- The hook denies `--mode full`/`--workers 4`.
- The watchdog kills a non-claude CPU burner past 600 CPU-s and leaves claude alive.
- `local_download` refuses over the cap and under the free-disk floor.
- `prlimit --fsize` truncates a fake oversized download into an error.

**P0, Part B: stop the crashes.**
1. **F1:** add `OOMPolicy=continue` to `scope_props`, plus a canary test. This is one line, and it fixes workers dying when their python child OOMs.
2. **The `hk.slice` aggregate:** move all scopes into the slice, give the slice `MemoryMax` = profile total and `CPUWeight=idle`, and get the user's decision on the semantics (§1.1). This fixes F2.
3. **`choom -n 1000`** in `wrap`, plus a read-back in `verify`.
4. **Sampler and memory ladder:** M1 hold and clamp, M2/M3 eviction through freeze → checkpoint → kill → requeue (`preempted` handled in step, objstep, lane and kickoff). Admission gate in `acquire_slot`.
5. **CPU ladder** on the slice quota, driven by non-harness CPU (F3), with hysteresis and recovery.
6. **The app banner** "Throttled: you're busy", the `compute.jsonl` transitions log, and the simulated-pressure test.

Item 1 (OOMPolicy) is a one-line change. It can ship with Part A's P0-C, since `wrap_job` touches the same code.

**P1**
1. GPU rule: the `runtime_status` gate (also a battery win), user-VRAM admission with `gpu=false`, and eviction instead of killing a pid when the user's VRAM rises.
2. Helper scopes for the four unscoped `python3` calls; a pausable helper timeout; freezing helpers at C2.
3. Classify `oom_kill` from `memory.events` (a claude OOM or an oomd kill becomes a requeue); learned `memory.peak` estimates per role.
4. `ManagedOOMPreference=avoid` on the harness's own unit; the Slack eviction notice; `hk limits test --adaptive`.
5. Deadline extension for throttled time; the flap guard switches to hold-only.

**P2**
- Measure a small `MemorySwapMax` for workers.
- An interactivity signal on X11, such as the XScreenSaver idle time. logind doesn't provide one here (F10).
- Using `io.pressure` for more than holding admissions.
- A history sparkline on the compute screen.
