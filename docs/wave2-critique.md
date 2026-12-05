# Opus critique of docs/wave2-design.md (5 Dec 2026), binding on the implementers

Every point here overrides the design where they conflict.

## Statistics and correctness

1. **V1: do not add a margin or raise the reuse exponent.** Both make promotion harder, and gq's failure was stalling.
   - Add σ_seed² to the bootstrap's gain variance instead.
   - Estimate σ_seed per family from two reseeds of the champion, using centred differences. This avoids the winner's-curse bias of pairing a selected champion with an unselected reseed.
2. **Reseeds must not affect counters:** `epoch_comparisons` (step.rs:652-656), `stall` (step.rs:1415), and same-family attempts (step.rs:1321,1587).
   - A reseed is one full kernel, not smoke + full (lanes.rs:452).
   - `RunOpts` gains a seed offset, carried through the 4 config builders (kernel.rs:219,358,438,525) but not the data kernel.
3. **V2: winner's curse.** ΔH comes from the holdout that promoted the candidate, so it is biased upward.
   - Shrink ΔH, or test ΔLB < 0 rather than ΔLB < ΔH.
   - Consecutive probes share a point, so they are not independent: account for that.
   - In code competitions `n_test` is unknown: fall back gracefully.
4. **V3: flag only when the canary gain is significantly below the open gain.** "Canary P(better) < 0.5" fires about 20–25% of the time on real gains at about 100 rows, and each false flag sets a 0.95 floor (more stalling). Make sure the power lost by carving the canary is acceptable, and document it.
5. **E2 refit leaks:**
   - Under time schemes, vault blocks sit between open blocks (vault.rs:48). A refit trained on later holdout blocks sees the future of vault rows. Exclude, or check the vault only against refits that see no later blocks.
   - `hk.cv_splits` drops rows that have no fold (hk_kit.py:304,317,323). Refit mode must assign fold ids to the added holdout and canary rows.
   - Refit files must be submitted before they can be picked, which spends daily submissions in the last 72 h. Plan for it.
   - The gate's data is written once (daemon.rs:809-833). Add an update path for when refits finish.
6. **E1:**
   - For accuracy and F1, fit weights on logloss and tune only the threshold on the metric.
   - The baseline single model gets an out-of-fold threshold too, so threshold tuning isn't counted as blend gain.
   - Allow a one-member "thresholded" output (bank.rs:558 currently rejects single-member results).
   - `predict_proba` shapes: binary (n,) or (n,2) needs its own check (score_cell.py:402 only covers multiclass logloss).
7. **Stacker:** choosing max(stacker, blend) and then comparing with the best single is a second selection step. Count it as an extra comparison.

## Declined and changed items

- **T5:** the auditor keeps Read and Grep. It has no code mode, and the minimal set is verdict_submit + Read + Grep + result_card. The brief's diff is cut to its last 8,000 characters (context.rs:891-901), so the auditor must be able to read hklib and inherited code.
- **Wave-1 residual:** exclude harness blends from blends with a blend-only predicate, not `harness_made` (daemon.rs:1516), which also matches reseeds.
- **T1:** keep the data dictionary for the strategist and in the restart brief only.
- **T6a:**
  - No Haiku for `debug_fix` on resumed sessions: a different model misses the cache for the whole transcript.
  - Benchmark with a fixed pass margin rather than a margin that grows with the baseline's noise, and with enough pairs (at least 10).
- **T4:** the CLI's 1-hour cache TTL is confirmed (`ephemeral_1h` in the probes in docs/own-loop.md); `WARM_S` = 50 min is fine.

## Implementation risks and missing tests

- **Wave 1 already landed** B7a (shared family key) and B7b (AST CV lint) on review-wave1, so E2's eligibility check and D2 can use them.
- **N1:** residuals need encoded string labels. Record which champion `resid_corr` was computed against, and have `quota_counts` use that recorded champion.
- **E3a:** keep the total number of shares within the cap after rounding.
- **Missing tests to add:**
  - reseeds excluded from comparisons, stall and quota;
  - σ under the winner's curse;
  - refit fold assignment;
  - the time-scheme vault leak;
  - the canary's false-flag rate;
  - gate data updated after refits.

## Groups

- **Order:** A (V1–V3) → B1 (E1 + adapter final picks) → B2 (E2) → C (N1, D1, D2, S1, E3b) → D (T1, T3, T4, T5, T6a, X1, E3a).
- **Shared files:** all groups edit daemon.rs, and C's context.rs changes are substantial. Each group keeps its edits local, and conflicts are resolved at merge.
- **Testing:** run a Colab suite after A + B, and again at the end.
