Exact-objective competitions now track the public frontier on their own. Upgrade if you run 0.1.4 or earlier.

## New

- **Public frontier tracker.** Every 3 hours the harness lists the competition's public notebooks (metadata only) and reads the score each title claims. New notebook versions that may beat us go to one private Kaggle ingest kernel.
  - That kernel verifies every task under fresh hidden salts.
  - A circuit becomes a champion only through our usual acceptance rule. The claimed score only decides what is checked first.
  - Every notebook version gets one recorded outcome: banked, no gain, no output, refused or failed. Failed ones are retried up to 3 times.
  - A notebook slightly below our score is still tried, because it can win a single task.
  - The strategist sees "Public best claim X vs ours Y".
- **Never waits for a Kaggle slot.** The tracker pushes only when a session is free right now, leaves our own verifies a lane, and keeps one ingest in flight at a time. Otherwise it defers and logs why, and you are notified after 6 deferrals in a row.

## Fixed

- **Ingests can't hang the loop.** A failed, vanished or timed-out ingest kernel used to stay pending forever, holding a verify lane. Now it is marked failed and its Kaggle session is released.
- **Ingest checks the version it mounts.** A cached copy of an older version is no longer used for the licence check and attribution.
- **One bad public output no longer fails the whole batch.**
- **The old daily auto-ingest is gone.** It never retried and could block on a Kaggle session; the tracker replaces it.

See `docs/public-frontier.md`.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.5_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.5_amd64.deb.sha256`.
