A fix release for 0.1.9. Upgrade if you run 0.1.9.

## Fixed

- **A restart no longer requeues ideas that are already done.** Older versions could leave an experiment's stage at "worker" after a stop. On its first start, 0.1.9 took three such experiments for interrupted rounds and queued their ideas again, although each had already finished through a later experiment. Now:
  - an interrupted round requeues its idea only while that idea is still running on that very experiment;
  - otherwise the experiment is just closed.

  The three ideas on the affected install were set back to done.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.10_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.10_amd64.deb.sha256`.
