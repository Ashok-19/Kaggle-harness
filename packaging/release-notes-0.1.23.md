New visuals in the app, and two guards against holdout overfitting. Upgrade if you run 0.1.22 or earlier, and restart the app.

## New in the app

- **Trajectories.** A new pane shows every experiment as a tree:
  - the competition's goal at the top, then idea families, then experiments with their pivots and debug rounds;
  - an outcome glyph per experiment: promoted, banked, no gain, refuted, blocked, failed, running, polish;
  - the champion's path in green, with a dotted line to "what we wanted";
  - new experiments only add rows at the bottom, so nothing jumps;
  - big families collapse automatically above 60 experiments;
  - zoom and pan, hover for words, click for detail, and a Table view.
- **Where experiments stop.** The Ledger opens with a funnel: how many experiments reached each stage, how many stopped there, and the most common reasons.
- **Live occupancy on Compute.** Over the last two hours: who holds each Claude slot, Kaggle CPU/GPU session and Colab VM, by competition. Waiting competitions are named. It refreshes with changes only.

## Overfitting guards

- **Holdout reuse raises the bar.** Every comparison against the same holdout adds optimism, so the P(better) a candidate needs rises with the number of comparisons in the split epoch: 0.80 at the start, about 0.89 after 10, about 0.94 after 100.
- **A sealed vault for final picks** (new splits). A fifth of the holdout, in whole blocks where the split has them, is kept out of every score, acceptance and blend. At the final-pick gate each pick is scored on it next to its holdout score, and a pick whose vault score is clearly worse is flagged as likely overfitting.

## Smaller footprint

- **Development builds** no longer carry dependency debug info: a test build is about 0.4 GB instead of about 12 GB. This doesn't change the installed program.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.23_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.23_amd64.deb.sha256`.
