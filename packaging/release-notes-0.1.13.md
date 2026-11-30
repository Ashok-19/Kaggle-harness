A capacity release. Upgrade if you run 0.1.12 or earlier.

## Changed

- **Kaggle CPU sessions: 5 at once** (was 4), Kaggle's real concurrent limit. The extra session goes to whatever waits: a build, a verify or audit shard, a public import, or a worker's `kaggle_analyze`. If Kaggle ever refuses with "too many sessions", the governor still lowers the cap by one for an hour. `HK_KAGGLE_CPU_SESSIONS` still overrides it.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.13_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.13_amd64.deb.sha256`.
