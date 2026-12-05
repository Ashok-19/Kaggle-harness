# Competition schema ("ontology")

Status: built in 0.1.27 (1 Dec 2026), the minimal version you chose after the evidence review.

## As built

1. **Holdout and test columns match.** The score, local, isolate and package cells give the solution's holdout exactly the test set's feature columns, in test's order. Train-only columns stay in the fit frame. This fixes a real bug: holdout inputs used to carry train-only columns that test doesn't have.
2. **Data dictionary.** The kickoff extractor, the same single call as before, also returns column meanings. Each must quote a page line that names the column; anything unquoted is dropped. After the probe, names are matched to the data's columns, ignoring case, and renamed to the data's spelling. The strategist's system prompt and the no-parent restart brief show them, capped at about 800 tokens; since wave 2 (T1) other roles' data cards keep only the exclusions.
3. **Exclusions (`Comp.exclude_features`)** come from two sources:
   - a quote-verified rule from the pages ("recorded after the outcome", "not available when predicting", "do not use");
   - your answer to a code-made question. A question is asked only when one column alone separates train from test (train-vs-test AUC ≥ 0.8, ≥ 25% of the signal), no quote settles it, and it isn't an id, target, time or group column. At most 2 are asked, "keep" is recommended, and an unanswered question keeps the column.

   Exclusions are always confirmed at kickoff. The cells drop them everywhere before solution code runs: fit, holdout, test, local checks, and the code-competition gateway via `_blend`. Ids and targets are never excluded.

## Evidence (research pass)

- **No measured gain from formal ontologies on ML-competition agents.** No study measures an OWL/RDF/SHACL ontology improving an LLM agent on Kaggle or ML-competition work.
- **Knowledge-graph retrieval often loses to plain retrieval** on fact lookup (arXiv:2502.11371, 2506.05690).
- **Knowledge injection on Kaggle-style benchmarks was mixed or slightly harmful.** AutoMind: +0.06 overall, worse on Easy. R&D-Agent: −3 medal points.
- **What helps: hard, code-enforced checks.**
  - MLE-bench: agents skipped an optional validator, and valid submissions were 44–55%.
  - Enterprise question answering with ontology-based check and repair: 16% → 72%.
  - Typed constraints halved compile errors.

So this design is a **typed competition schema whose rules are enforced in code**. It uses no OWL reasoner and no graph retrieval. It fills the gap the harness has today:
- No typed model of column roles, availability at prediction time, units and ranges, label structure, or domain rules.
- Target and feature leakage are judged only by the auditor model.
- Submissions are already written by the harness (score and package cells), so submission validity is covered.

## Benchmark (1 Dec 2026)

Driver: `live_bench_schema`. `HK_SB_TASK` is leak, timeseries, units or control; `HK_SB_ARM` is A (none), B (dictionary), C (exclusions) or D (both); `HK_EXEC_COLAB` runs the probe, split, tools and grading on Colab.
- **Agent:** Haiku 5.5 low on the own engine.
- **What runs for real:** the probe, extractor, question trigger, split job, data card and score cell. Questions are answered from each task's ground truth.
- **Grading:** hidden test labels.

31 of 60 planned runs finished. The rest failed on `colab exec` hangs, then were cut for time. Mean (sd, n):

| Task (metric) | A: none | B: dictionary | C: exclusions | D: both |
|---|---|---|---|---|
| Leak (AUC, higher is better) | 0.594 (0.008, 5); holdout said 0.967 | 0.592 (0.006, 4); holdout said 0.967 | **0.748** (0.002, 4); holdout 0.764 | **0.752** (0.004, 2) |
| Time series (RMSE, lower is better) | 60.0 (2.0, 4); holdout said 32 | 61.4 (1 run) | **47.1** (0.4, 2) | **46.7** (1 run) |
| Cryptic units (AUC) | 0.812 (0.003, 4) | 0.814 (0.008, 2) | n/a | n/a |
| Control (AUC) | 0.702 (0.002, 6) | 0.699 (0.003, 4) | n/a | n/a |

- **Exclusions work:**
  - In arm A, every leak and time-series run used the bad column. Its holdout looked excellent while the real score was poor.
  - With the column removed, test AUC rose by about 0.15 and RMSE fell by about 22%, and holdout matched test.
- **The dictionary made no measurable difference.** Telling the model what a column means did not stop it from using the leak: 4 of 4 runs still used it. On control it scored −0.003, within noise. Removing the column in code is what works.
- **The extractor found the leak and time-series exclusions from the data page in every run.** The train-vs-test question never fired for them.

**Real competitions:** the extractor on titanic, casmi and rogii2 kept 6, 17 and 3 correct column meanings and invented no exclusions. It costs about 13–21k input and 0.4–1.1k output tokens, in the extraction call kickoff already makes.

**Limits:**
- A leak the pages don't describe is caught only by the train-vs-test question. That missed this benchmark's leak, because the leaked column's overall distribution barely differs between train and test.
- The dictionary has not shown a measurable gain.
