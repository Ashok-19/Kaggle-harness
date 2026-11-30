A speed release for exact-objective competitions. Acceptance is unchanged. Upgrade if you run 0.1.8 or earlier.

## Faster

- **Audit salts run in parallel kernels.** A verify kernel now stops after the smoke and full runs. The best candidate per task is then audited in 2 shard kernels of 4 salts each, running side by side.
  - For invsqrt (about 1100 s per run), a promotion takes about 1.3 h instead of about 3 h.
  - The shards' results are merged by exactly the rules of the old single-kernel audit.
  - Each shard is checked against the first kernel: the same bytes, the same data, and the salts it was given.
  - If the champion changed in the meantime, nothing is pushed for a candidate that no longer beats it.
  - Set `audit_shards: 0` in the competition's objective settings for the old behaviour.
- **Worker sessions no longer hold up the loop.** A worker round (the first one, or a debug round after a build) runs as a background task. Meanwhile the loop keeps collecting builds, pushing verifies and dispatching other ideas. A worker round still holds its build lane.
  - After a restart, a round that was cut off is recorded as interrupted and its idea requeued.
  - Identical resubmissions are still never rebuilt.
- **No planning stall:** research and the strategist no longer run inside the loop while every Claude slot is busy.

## Fixed

- **Colab jobs no longer count as Kaggle sessions** when the session governor is rebuilt at start.

See `docs/speed-2.md`.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.9_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.9_amd64.deb.sha256`.
