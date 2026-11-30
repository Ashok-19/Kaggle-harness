A speed release. An audit of the live gq loop measured where wall-clock time went; this release removes the biggest delays without changing what gets accepted. Upgrade if you run 0.1.7 or earlier.

## Faster

- **Verification is staged:**
  - identical artifacts, such as public forks, are verified once;
  - every candidate gets the quick smoke run and, if it passes, the full run, cheapest first;
  - only the best full cost per task that beats the champion gets the 8 hidden audit salts, and the next one only if that audit fails.

  Acceptance is unchanged: only an audited candidate can be promoted, as before. This applies to public imports and to our own experiments.
- **Public imports run two at a time** while at least two Kaggle sessions are free. Our own kernels always keep one.
- **Worker code can `import hk` from anywhere** in its work folder. 14 workers had failed that check and fell back to copying the champion.
- **No second build of identical code:** a resubmission identical to the last build is not built again; a deterministic objective gives the same bytes. One experiment had re-run a 621 s build this way.
- **The loop never waits for a Kaggle slot:** a build or verify push takes a session only if one is free now, and otherwise tries again next tick.
- **Polling:** a busy loop polls every 30 s instead of 120 s. 120 s polling had added about 40% to each build round trip.
- **Error retries:** a one-off tick or step error (such as a memory preemption) retries in 30 s instead of 5 min.
- **Planning off the critical path:** research and the strategist run in the background while enough ideas are queued to fill the build lanes. They used to block every dispatch for 2–3 minutes.

## Fixed

- **Colab works behind a DNS that refuses `colab.dev`:** every Colab command the harness runs falls back to Google's DNS-over-HTTPS for `*.colab.dev` names only. No system setting changes.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.8_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.8_amd64.deb.sha256`.
