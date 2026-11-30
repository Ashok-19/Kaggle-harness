A fix release for exact-objective competitions. Upgrade if you run 0.1.3 or earlier.

## Fixed

- **A verify retry no longer re-pushes forever.** After a failed verify kernel was retried, the harness recorded the new push as a second job and kept finding the first one, which had no kernel. It then pushed the same verify again on every pass. One experiment was pushed 47 times in two hours, and the one-retry cap never applied. A retry now fills the existing job and keeps its attempt count.
- **No more stuck loop waiting for a Kaggle session.** Those re-pushes needed a fifth CPU session while the four lanes already held four, and only the waiting loop could free them. The competition stopped for hours, and a plan change past its veto window didn't apply. Now a kernel that still holds a session is never pushed again:
  - if it's still running, the push is refused with a clear error;
  - if it has finished, its session is released first.
- **Salted scripts no longer stay on disk.** The verify, re-verify and ingest scripts hold the audit salts.
  - They're now written only once a Kaggle session is held, and removed after the push whether it succeeded or failed.
  - Before, a failed or waiting push left its script behind, and ingest scripts were never removed.
  - None of these files were ever committed to the harness branch.
- **Event reads around midnight UTC.** Reading recent events skipped rows written before the event index's first day. The digest could then miss them, for example the time paused by usage pacing.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.4_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.4_amd64.deb.sha256`.
