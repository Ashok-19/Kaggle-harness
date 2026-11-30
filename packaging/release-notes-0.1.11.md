Workers stay on the problem. After 54 experiments on gq without a promotion, this release makes the harness, not the worker, decide when a round is over. It also gives workers what they lacked to measure: Kaggle-side analysis and shared tools. Upgrade if you run 0.1.10 or earlier.

## New

- **Structured submits** (exact-objective competitions).
  - A worker submits `candidate`, `refuted` or `blocked`, always with the measured Step-1 number and how it was obtained.
  - A refutation needs a number and the claim it falsifies. `blocked` is accepted only after the worker tried `kaggle_analyze`.
  - A copy of the champion is not a candidate.
  - Refuted and blocked runs spend no build kernel.
- **Keep going:** after a refutation or a block, the harness resumes the same session (cheap, its cache is warm) and asks the worker to pivot to the nearest untried variant, up to 3 times per experiment. Not while you're over the usage cap: then the idea is requeued.
- **Refutations steer planning:** each one becomes a dead end scoped to its task, so the strategist can't re-propose that claim and similar proposals are refused. A code-kept table of idea families goes into every brief: runs, no gains, refutations, blocks and promotions.
- **`kaggle_analyze`:** a worker runs an analysis script in a private Kaggle CPU kernel with the task champion attached, and reads its output in the same session. It waits in short steps, takes a Kaggle slot only while another stays free, and the loop releases the slot even if the worker never asks again. It ends the "champion invisible locally" problem on dqi.
- **Shared tool library:** a worker can share up to 3 modules per submit (a circuit parser, a census, a simulator).
  - Each is compile-checked and frozen with a hash, outside the worker-writable folder.
  - Later workers see it in their brief and can import it.
  - Any build or analysis that imports it gets it bundled in.
- **Faster public imports:** one import kernel per task, up to 3 at once, so quick tasks bank while a slow one still verifies.

## Fixed

- **A usage limit or memory preemption no longer closes an idea** in a background worker round (a regression from 0.1.9). The idea is requeued, with no failure row.
- **Worker files are never read through symlinks.** The harness runs outside the sandbox, so a symlink could otherwise have pointed it at harness-only files.

See `docs/persistence.md`.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.11_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.11_amd64.deb.sha256`.
