# Colab compute lane

Status: built in 0.1.7 (`colab.rs`, `colab_job.rs`, `kit/colab_bootstrap.py`, `kit/colab_poll.py`, `kit/colab_release.py`). The lane is off until `hk colab on`. An Opus agent reviewed the design before it was built; its changes are folded in below.

## What it's for

Your choices, 30 Nov 2026:

- **GPU overflow.** A GPU experiment goes to Colab when the Kaggle GPU lane is busy, or when Kaggle's weekly quota says to wait more than an hour.
  - It runs on a T4 with high RAM (Kaggle's T4×2 has about 29 GB of RAM, a standard Colab T4 about 13 GB).
  - When Colab has no high-RAM T4, it uses a standard T4.
  - A quota `Refuse` (you set GPU hours to 0) never overflows.
- **Bigger accelerators.** An idea tagged `accel:<T4|L4|G4|A100|H100|v5e1|v6e1>` runs on that Colab machine.
  - L4 starts automatically; A100, H100, G4 and the TPUs open a `colab_run` gate first.
  - A machine only Colab has waits for Colab rather than falling back to Kaggle.
  - The kit has no TPU support yet, so TPU jobs only make sense for code written for TPUs.
- **High-RAM CPU.** An idea tagged `mem:high`, or a Kaggle run that died of host OOM (`kjobs::is_oom`, retried once), runs on a Colab high-RAM CPU VM.
- **What stays on Kaggle:** Kaggle CPU kernels are free and stay the default for CPU work, so gq never uses Colab. Code competitions never use Colab, because a VM there has internet. Data prep and downloads are not sent to Colab.

## Compute units

Rates were measured on 30 Nov 2026 as the change in the account's `consumptionRateHourly` when one VM starts:

| Machine | CU/h |
|---|---|
| CPU | 0.08 |
| CPU high-RAM | 0.26 |
| T4 | 1.24 |
| TPU v5e1 | about 3.26 |
| L4, T4 high-RAM, G4, A100, v6e1 | see `colab.json` (no capacity during the probe) |
| H100 | not available on this account |

Rates live in `colab.json` under `rates` (`hk colab rate <key> <cu>`). The built-in table is a high fallback.

## Budget, enforced in code

**Settings** (`<hk_home>/colab.json`):
- `monthly_cap_cu`: 180;
- `user_reserve_cu`: 20, the balance always left for you;
- `auto`: `cpu-hm`, `T4`, `L4`;
- `max_vms`: 3, and `max_accel_vms`: 1. Measured on 30 Nov 2026: the account holds 4 sessions in all, your own included, and a second T4 was refused.

**Ledger.** `<hk_home>/colab_ledger.jsonl` is shared by all competitions:
- a reserve row is written before `colab new`: timeout plus 30 min, times the rate, times 1.2;
- a settle row is written at stop: wall hours from assign to stop, times the rate;
- a cancel row is written if no VM was ever assigned.

**Admission** (`colab::admit`). A job starts only if all of these hold:
- the lane is on and not blocked;
- fewer than `max_vms` harness VMs are running, and for a GPU or TPU, fewer than `max_accel_vms`;
- the month's used plus reserved CU, plus this reservation, stays ≤ 180;
- pacing: what's used so far stays ≤ 180 × min(1, 1.5 × the share of the month elapsed);
- a fresh `colab usage` balance, minus this reservation, stays ≥ 20. If `usage` fails, the job waits.

The harness never buys units and never runs `colab pay`.

The balance may include units you bought, and the API can't tell them apart. The cap counts calendar months (UTC), not your grant date.

**Watchdog** (each tick): past the job's timeout plus 30 min, or past its CU reservation, the VM is stopped and the run fails.

## How a job runs (the tick never waits)

A job is `<hk_home>/colab/jobs/<session>.json`. It is written, together with its reservation and under a global lock, before any VM exists. Phases:

1. **Reserved → Assigning.** The harness records the unnamed sessions, then starts `colab new` as a detached process (`setsid sh -c … >new.log; echo $? >new.rc`). The CLI gets a 240 s request timeout and no retries.
2. **Assigning → Assigned.** On a later tick, if `new.rc` is 0 or our name is listed, the VM is ours.
   - **On failure:** any session that appeared without a name during our `new` and matches our hardware is released by endpoint (`kit/colab_release.py`, run with the CLI's own client), and you're notified. On 30 Nov the probe left a TPU billing 3.3 CU/h exactly this way.
   - **Anything that can't be released** blocks the lane (`colab/blocked.json`) and notifies you.
3. **Assigned → Launched.** `mkdir`, then upload `main.py`, `bootstrap.py`, `job.json` and `~/.kaggle/kaggle.json` to `/content/hk`. A short exec launches `setsid nohup python3 bootstrap.py &`. The bootstrap:
   - moves the token to tmpfs (`/dev/shm/hk`, mode 600);
   - downloads the competition, dataset and kernel sources in a child process into `/kaggle/input/...`, the layout of a Kaggle kernel;
   - **deletes the token before any job code runs**;
   - runs `main.py` under `timeout` as an unprivileged user where one can be made, logging to `/kaggle/working/hk.log`, and records `hk.done` and `hk_env.json`.
4. **Launched → done.** Each tick runs one exec of `colab_poll.py`, which prints a sentinel line `HKCOLAB {json}`.
5. **Collect.** The harness fetches the last 200 KB of the log through exec. Allow-listed outputs are downloaded after the local download gate checks their sizes. Then it stops the VM and settles the ledger.
6. **Sweep** (every 10 min, and `hk colab sweep`): any `hk-*` session whose job is missing or finished is stopped. Sessions the harness didn't name ("?", like your own) are never touched.

**Failures.** A run that never happened (no capacity, VM reclaimed) goes back to the lane and is retried 10 min later; it doesn't count. A finished run that failed counts as the experiment's one Colab run, so environment failures don't burn CU twice.

## Safety

- **Allowlisted subcommands:** `new`, `upload`, `exec`, `download`, `stop`, `sessions`, `status`, `usage`, `version`. Never `pay`, `drivemount`, `auth`, `ssh`, `logout` or `--keep`.
- **Every call:** closed stdin, so a missing login can't hang on a prompt, and a hard timeout.
- **Isolation:** the harness's sessions live in `<hk_home>/colab/sessions.json`, apart from yours.
- **Login:** you do it once (`colab usage` in a terminal). The token stays in your keyring, and it works from the systemd service.

## Commands

`hk colab status | on | off | rate <key> <cu> | sweep | release <endpoint> | unblock | selftest`.

`selftest` runs a 20 s job on a standard CPU VM through every phase, about 0.01 CU.

## Not built

- REST API calls (later, if the CLI's internal endpoints break).
- Data prep on Colab.
- Packaging on Colab.
- A per-competition CU share.
- Cleanup of the CLI's `history/` for harness sessions.
