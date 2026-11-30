More score from free compute, fewer wasted tokens. Upgrade if you run 0.1.19 or earlier.

## New

- **Polish lane (exact-objective competitions).** When at least 2 Kaggle CPU sessions are idle, the harness re-runs a proven build that searched (`hk.anytime`), starting from the current champion with a new seed. It goes through the normal verify and audit, uses no Claude tokens and never holds a worker's build lane. A build retires after 3 runs without a promotion.
- **Inspirations.** Worker briefs show our two best near-misses on the task as code outlines, about 300 tokens, so workers can combine ideas instead of only climbing the champion.
- **Near-duplicate submissions are refused once.** A solution 97% or more the same as an earlier one on the task is refused, with the run it matches and how that run ended. Resubmitting the same code confirms it, since on an exact objective a one-constant change can be the whole idea.
- **Disk alert.** When free disk gets within 3 GB of the harness's floor, you get a ping. Below the floor, downloads are refused and workers' Kaggle analyses fail. This happened on gq on 30 Nov, caused by build caches.

## Fixed

- **Workers no longer burn calls on `sleep N; tail` loops**, which the CLI blocks. The brief now gives a one-call wait that works.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.20_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.20_amd64.deb.sha256`.
