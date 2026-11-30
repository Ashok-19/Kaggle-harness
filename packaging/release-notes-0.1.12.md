A fix release for 0.1.11, from watching it live. Upgrade if you run 0.1.11.

## Fixed

- **A refutation must rest on a measurement made in that session:** a Kaggle analysis, or a local Python check. In 0.1.11 a worker "refuted" an idea 18 seconds in, by quoting the champion's cost from its brief. That opinion was recorded as a dead end. The bad dead end on the affected install was retired.
- **An analysis waits for a free Kaggle session** inside the call (up to its wait time), instead of being refused at once.
- **An analysis that never started counts for nothing:** not against the worker's analysis budget, and not as "tried `kaggle_analyze`", which a `blocked` report requires.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.12_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.12_amd64.deb.sha256`.
