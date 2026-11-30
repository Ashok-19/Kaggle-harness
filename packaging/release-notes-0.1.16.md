A security and reliability release. Upgrade if you run 0.1.15 or earlier.

## Security: holdout labels are no longer reachable from worker code

Experiment kernels used to run worker code in the same process as the scorer, with the competition attached. The full train file, holdout labels included, was on disk. A path built at run time gets past any lint, so a worker could read the labels and fit the holdout.

- **Experiment kernels never attach the competition now.** One harness "data" kernel per split writes the fit side, the holdout's features without targets, test, and the sample submission. Experiment kernels (and Colab VMs) attach only that.
- **The harness scores the holdout itself**, from the predictions, against labels only it holds. The scores are the same as before, including multiclass logloss and string labels.
- **It fails closed.** No experiment kernel is pushed until the data kernel is ready, and after 2 failed builds experiments stop with the cause.
- **A red-team test** searches every file a kernel can see for holdout labels and finds none.

## Fixed

- **A restart no longer fails running workers.** A worker round cut off by a restart is resumed in the same experiment: its session if still warm, otherwise a fresh start on the same task. Before, the experiment failed and the idea was requeued (18% of gq's experiments). At most 2 resumes per experiment.
- **Exact-objective competitions accept any real gain.** The minimum relative gain was 0.0001, which turned down public versions that genuinely scored better. Scores are exact, so the default is now 1e-9 (float rounding only). The salt-spread rule still guards salt-dependent tasks.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.16_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.16_amd64.deb.sha256`.
