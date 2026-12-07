## 0.1.55

An overfit review found ways the harness could still pick or trust noise. This release closes the ones that can be closed in code.

- **Final pick #1 is the champion.** A banked run that the acceptance rule rejected (its gain within noise) could sit a hair above the champion on point score and become final pick #1, bypassing the bar. Pick #1 is now the champion whenever it's banked. Rejected runs can still be pick #2, for diversity.
- **The headroom rule is a stricter test.** Accepting a run on its gain in the weakest stratum alone gave each run a second chance to pass. That route now needs a Bonferroni-tightened P(better), so the two routes together accept noise no more often than one test would.
- **Hard-coded seeds are refused.** A literal seed (`SEED = 0`, `random_state=42`, `RandomState(0)`, `manual_seed(1)`…) fails the solution lint. Seeds must come from the run's seed: `hk.SEED`, or `HK_SEED` in adapter kernels. Before, reseeds of such solutions reran the same seed, so seed noise read as zero and acceptance trusted gains that may have been seed luck.
  - An older champion with hard-coded seeds is no longer reseeded (that measured nothing and took a lane).
  - Its identical reseed no longer marks its whole family "deterministic".

**Not closed by this release:**
- Public inputs (models or libraries trained on the full train set) can carry holdout labels. Only the auditor checks this; the code doesn't.
- On CASMI, the champion's gain is all in the library stratum, and the champion has never been probed on the LB. Probing it is a submission, so that's your call.
