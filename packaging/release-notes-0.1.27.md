This release adds a competition schema: column meanings quoted from the competition pages, and columns kept from the model's code when they aren't available at prediction time. It also fixes a holdout bug. Upgrade if you run 0.1.26 or earlier, and restart the app.

## New

- **Excluded columns.** Kickoff now finds columns the pages say can't be used, such as ones recorded after the outcome or present only in train. Each needs a verified quote.
  - **Asking:** when code sees one column alone separating train from test and no quote settles it, it asks you at most 2 questions, with "keep it" recommended. Most competitions get none.
  - **Confirming:** you confirm the exclusions on the kickoff screen.
  - **Enforcing:** the harness removes them before any solution code runs: local checks, Kaggle runs and the code-competition package.
- **Data dictionary.** The data card shows each column's meaning, quoted from the competition's data page and capped at about 800 tokens. It comes from the extraction call kickoff already makes: no new step and no new wait.
- **Benchmark tools.** The own-engine and schema benchmarks can run every heavy step on a Colab runtime, so your machine stays free. Only `claude` runs locally.

## Benchmark (Haiku 5.5 low, own engine, hidden test labels)

- **Exclusions:**
  - Leak task: test AUC 0.594 → 0.748 (5 vs 4 runs). Without them, every run used the post-outcome column and its holdout (0.967) hid the problem.
  - Time series: RMSE 60.0 → 47.1, about 22% lower.
- **Dictionary:** no measurable effect on the cryptic-units and control tasks (±0.006 AUC). It's kept because it costs a few hundred cached tokens.
- **Coverage:** 31 of 60 planned runs finished; the rest were lost to Colab CLI hangs. Full table in docs/ontology.md.

## Fixed

- **Holdout columns now match test.** The holdout given to a solution used to include train-only columns the real test set doesn't have, so holdout scores could look better than the test result. Holdout now has exactly the test set's feature columns, in the same order.
- **Exclusion questions skip time and group columns,** which separate train from test by design.
- **Page column names match the data in any case** (`pclass` on the page, `Pclass` in the data).
