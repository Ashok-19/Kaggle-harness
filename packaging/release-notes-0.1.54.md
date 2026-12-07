## 0.1.54

An audit of every release note from 0.1.40 to 0.1.53 against the running code found 9 claims that were not fully true. This release fixes the ones in code and corrects the rest here.

**Fixed in code**
- **Held lanes and the GPU (0.1.52).** A lane held after you stop its run on Kaggle no longer blocks the next GPU run: before, the GPU push check still saw it as "the GPU lane is busy". It also no longer counts toward the one extra rerun lane.
- **Starved ideas (0.1.50).** Only ideas requeued after their own failure are excluded. Before, the check missed "harness error … requeued" ideas, and it wrongly excluded ideas requeued after a user stop, a pause or a harness restart; those can now be marked starved and moved up.
- **Earlier-work datasets card (0.1.44).** Approving or declining it now wakes the strategist to re-plan, like the other data cards.
- **`hk comp pause` (0.1.43).** The CLI now tells the service right away. Before, its agents could keep running for up to a minute.
- **No GPU hours (0.1.50).** A run refused because the competition has no GPU hours no longer counts against its idea's family.
- **Time limits in the brief (0.1.45).** A GPU notebook's reproduction is now told it runs on a Kaggle GPU, not "Kaggle CPU".

**Corrected claims**
- **Dead-end repeats (0.1.43).** An idea that repeats a dead end must name the dead end's id. The harness does not check that the idea explains what is different.
- **Strata (0.1.44, 0.1.53).**
  - The leaderboard probes give a stratum's weight only when exactly one stratum scores above zero.
  - The per-stratum acceptance rule applies only to adapter scorers with per-unit scores and stratum labels. Other scorers keep the pooled rule.
