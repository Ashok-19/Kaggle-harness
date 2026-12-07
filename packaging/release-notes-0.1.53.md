## 0.1.53

Acceptance now accounts for strata. The holdout's mix of strata (for example library vs unseen units on CASMI) is not the test's. Until now that was only mentioned in the agent's brief; the champion rule ignored it.

- **No stratum may regress.** A run that is significantly worse on any stratum (by more than 0.01) is not promoted, even if its pooled holdout gain is positive. A gain on one stratum can't hide a loss on another.
- **Headroom gains count.** A run with a significant gain on the stratum where the champion scores worst is promoted, as long as no stratum regresses and its pooled holdout gain is no worse than −0.01. The pooled rule alone would reject it.
- **No fitted weights.** The leaderboard probes can't measure every stratum's weight yet, so none is guessed. The card's acceptance detail lists each stratum's gain, P(better), the champion's score and the rule applied.
- Competitions without strata labels keep the old rule unchanged.
- Tested: an adopted Kaggle run (`hk adopt`) is collected, scored and recorded as exactly one ledger row.
