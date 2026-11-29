A fix release for the adaptive compute layer in 0.1.0. Upgrade if you run 0.1.0.

## Fixed

- **A new worker no longer evicts itself.** With swap full, a worker's own start-up stalls set off the host memory trigger. The controller read that as your memory emergency and evicted the worker it had just started, even with 4.6 GB free. A burst now counts as an emergency only if your own apps stalled in the same interval, or free memory is below the reserve.
- **Clearer reason text.** After a memory spike, the Compute line used to say "memory tight: 4.7 GB free (needs 3.0)" even when 4.7 GB was free. It now says "settling after memory pressure", with what you actually stalled.

Everything else is unchanged from 0.1.0; see the [0.1.0 notes](https://github.com/Ashok-19/Kaggle-harness/releases/tag/v0.1.0).

## Install

```bash
sudo apt install ./kaggle-harness_0.1.1_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.1_amd64.deb.sha256`.
