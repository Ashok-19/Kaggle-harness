## 0.1.44

- **Holdout scores by stratum.** Each result card and brief now shows the holdout score per validation stratum, and LB probes fit what each stratum is worth on the LB.
  - For CASMI the gap is now visible: the champion scores 0.90 on "library" structures and 0.00 on "unseen" ones.
  - Its LB is about 0.164 × the library score, because the test has far fewer class-1 structures than the holdout. The real headroom is in unseen structures.
- **Your earlier-work datasets can be used.** When the earlier work's claims cite your own private Kaggle datasets, one card offers them, for example the 3.2 GB candidate tier and the 4.96 GB FP store.
  - On Allow, they go on the allowed sources. An idea gets one attached by adding `dataset:<ref>` to its refs, and its brief shows where the files are mounted.
- **Deciding a data card wakes the strategist.** Approving or declining a notebook-inputs, external-data or earlier-work card makes the strategist re-plan with what is now allowed.
- **The public score floor is read.** Notebook titles that claim a score near the top 3 of the leaderboard now count, not only claims near our own score. Before this, CASMI had no public floor and no "a known mechanism is missing" alarm.
