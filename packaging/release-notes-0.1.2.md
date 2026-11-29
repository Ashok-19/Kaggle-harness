A fix release for exact-objective competitions (such as Google Quantum AI). Found on the first live run after 0.1.1. Upgrade if you run 0.1.0 or 0.1.1.

## Fixed

- **Workers can read the competition data again.** The worker permission rules denied Read on every hidden workspace path, including the read-only data mirror that objective competitions bind for local checks. Workers could not see the circuits, so they submitted the reference solution unchanged. Read-only binds are now readable; Edit and Write on them stay denied.
- **No more resuming into the context ceiling.** The objective worker loop always resumed the stored session. After a stop near the context ceiling, it resumed straight into the ceiling and used up every debug round in seconds. It now records each session's context size, restarts fresh from a checkpoint at the ceiling, and resumes only small, warm sessions, as the scored loop already did.
- **Clearer brief.** The objective brief now says optimisers and searches go inside `build()`, which runs in a Kaggle CPU kernel. Locally a worker only reads data and smoke-checks.
- **A test no longer rewrites a committed fixture file.**

See the [0.1.0 notes](https://github.com/Ashok-19/Kaggle-harness/releases/tag/v0.1.0) for the full feature list.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.2_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.2_amd64.deb.sha256`.
