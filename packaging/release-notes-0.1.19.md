Adds competition adapters (any competition type), per-competition token accounting and builds that keep searching. Also fixes a 0.1.16 bug. Upgrade if you run 0.1.18 or earlier.

## Fixed

- **The label-isolation data kernel was always judged failed** (0.1.16 to 0.1.18). Its result line has no experiment id, so the typed parser rejected it, and after 2 tries a competition's experiments would have stopped. It now reads as plain JSON. No live competition hit it: titanic is paused, and gq does not use it.

## New: competition adapters, for competitions the tabular path can't handle

Examples: spectra-to-molecule identification, LLM-text attribution, ranking, images.

- **An adapter is the competition-specific code.** It defines:
  - the unit of generalisation and its keys (group, time, dedup, novelty);
  - how to load data without labels;
  - the metric, wrapping Kaggle's official metric notebook when there is one;
  - the submission writer.
- **`hk adapter enable <slug>`** puts a competition on this path, before its first split.
- **`hk adapter draft <slug>`** runs an Opus author. It can only probe the data in Kaggle kernels, write `adapter.py` and run the self-test; it cannot approve anything.
- **The self-test runs in a Kaggle kernel.** It checks:
  - units are unique and keys cover them;
  - perfect predictions beat the baseline;
  - unit order doesn't change the score;
  - misaligned predictions score worse;
  - unit scores aggregate to the score;
  - the prepare/load round trip works;
  - no holdout label leaks into the prepared inputs;
  - the submission writer works.
- **`hk adapter gate <slug>`** opens the approval gate, only after the self-test of that exact source passed. Approving pins the adapter by sha.
- **Experiments on an adapter competition use a grouped holdout.** No dedup key crosses the holdout line. The kernels see label-free inputs only, the harness runs the metric itself, and acceptance is a paired bootstrap of unit scores by group. With fewer than 30 groups, the bar rises to P(better) ≥ 0.95.

## New: token accounting per competition

- **Every Claude run is charged to its competition and role**, in `<ws>/tokens.jsonl`. Weights per model are learned from usage readings, with a default table until then.
- **`hk tokens <slug>`** shows score gain per dollar and per weighted token, by role, idea family and model. `hk tokens --all` gives one line per competition.

## New: anytime builds (exact-objective competitions)

- **Builds can start from the champion and keep improving it** until the time budget is nearly used: `hk.seed_artifact(task)` and `hk.anytime(step, state)`.
- **The result card shows how much of the budget a build used.** Existing builds run unchanged.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.19_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.19_amd64.deb.sha256`.
