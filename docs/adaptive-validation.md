# Adaptive validation: any competition type, one set of rules

Status: reviewed (Opus critique, 30 Nov 2026). The revisions below supersede the first draft where they differ. Step 0 is built (0.1.16). Steps 1-3 are built in 0.1.19: `adapter.rs`, `kit/adapter_*.py`, `hk adapter enable|draft|selftest|gate|show`. Step 4 is built: unit-score acceptance with a grouped bootstrap (`accept::paired_bootstrap_units`), fixed resamples for non-decomposable metrics (`accept::paired_resamples`), the comparison-count bar (`accept::reuse_adjusted`) and the 30-unit guard, shared by every bootstrap (`accept::decide`). Step 5 is built: the finals vault for tabular and adapter splits, a paired check against the runner-up (`vault.rs`). Step 6, the per-probe LB interval check, is not built yet.

## Problem

Holdout scoring is built for tabular data from end to end:
- `Task` is binary, multiclass or regression.
- The metric is one of 7 built-ins: `score_cell.py` in the kernel, `accept.rs` and `bank.rs` locally.
- Data is one `train_file` and one `test_file` table keyed by `id_col`, with `target_cols`.
- Split schemes are a fixed enum over named columns (`cv.rs`).
- The adversarial check is a GBDT on tabular features.

Anything else falls to `LbOnly`: no holdout and no acceptance statistics, so the public LB is the only signal, which is the classic overfitting setup. Two examples:
- **Mass spectra to molecule (CASMI26):** 3 GB of spectra in parquet. The answer is a ranked list of molecules. Generalisation means unseen structures, so the split must group by scaffold or InChIKey.
- **Name That LLM:** text classification with a tiny visible test set, probably a hidden test scored by Kaggle. Leakage runs through shared prompts or sources.

Competitions on vision, audio, ranking, segmentation, detection, retrieval or generation each break a different assumption. The harness must not grow a type list. The competition-specific parts become code written per competition. The harness keeps the rules, and every rule is checked in code.

## Design

### 1. The adapter: competition-specific code, pinned and approved

At kickoff the researcher writes `<ws>/adapter/adapter.py` from the data, the competition's data and evaluation pages, and the sample submission. It is a plain module with fixed entry points:

| Function | Returns | Used by |
|---|---|---|
| `units(root)` | A table of train units: `uid`, plus optional `group`, `time`, `strata` and `dedup` keys | the split job |
| `load(root, uids)` | Opaque train or holdout inputs for those units, with labels separate | score kernel |
| `load_test(root)` | Opaque test inputs and their ids | score kernel |
| `labels(root, uids)` | Labels of those units, in any structure | score kernel only |
| `metric(labels, preds, uids)` | A float; `direction` is a module constant | score kernel, local re-score |
| `check_preds(preds, uids)` | Raises on malformed predictions | score kernel |
| `to_submission(preds, ids, sample_path, out_dir)` | Writes the submission file(s) | full runs |
| `features(root, uids)` | Optional: a numeric matrix describing inputs, for shift checks | split job |

- A **unit** is whatever one prediction is about: a row, a spectrum, a document, an image, a query.
- **Keys** carry the domain knowledge: scaffold for molecules, prompt or source for LLM text, patient or site for medical images, time for forecasting.
- The adapter decides how to compute keys. The harness decides how they are used.

**Pinning and approval:**
- The adapter is pinned by sha, like the exact-objective evaluator. The adapter, its sha and a one-page summary go to a new `adapter` gate at kickoff. Any later change goes through the existing `cv_change` gate and starts a new split epoch.
- Workers read the adapter, read-only, to learn the data interface. They never get `labels()` output for holdout units: the kernel computes the metric.

**Existing tabular competitions:** they keep working unchanged. A built-in tabular adapter wraps today's code, with the same 7 metrics, so nothing migrates by hand.

### 2. Solution interface

The worker's `solution.py` keeps `fit(train, unlabeled)` and `predict(model, x)`. The arguments are whatever `load` returns: DataFrames for tabular, paths or arrays for spectra or images, lists of strings for text. The brief shows the adapter's docstring for the types. The kernel never interprets the values. It passes them through and calls `check_preds`.

### 3. Generic rules the harness enforces in code

The adapter supplies keys and code. These checks run in the split kernel and the score kernel, whatever the data type, and their results are stored with the split epoch.

1. **Grouped split from the keys.** The split job assigns holdout and folds from `group`, `time` and `strata`, using the existing purge and embargo logic, with keys in place of named columns.
2. **Leakage check.** If `dedup` keys are given, no `dedup` value may appear on both sides of the holdout line. If `features` is given, the share of holdout units whose nearest train neighbour is closer than the train-to-test nearest-neighbour distance is measured. A large excess means the holdout is easier than test. The split job then refuses, and proposes the next coarser key the adapter offers.
3. **The holdout looks like test.** Adversarial AUC is computed for train vs test and for fit-side vs holdout, on `features`, or on a generic fallback (hashed token counts for text, summary statistics for arrays). The holdout should be at least as far from the fit side as test is from train. If it isn't, the split goes to the user gate with the numbers. Today this check exists for tables only.
4. **The metric is checked against Kaggle.** At the first LB probe, the adapter metric's holdout score is compared with the LB. Over later probes, the rank agreement between holdout and LB is tracked: Spearman over probes, at least 3. A break opens a `cv_change` gate. Part of this exists already: `record_lb` and the auditor's transfer-break proposal.
5. **Acceptance without per-row metrics.** The bootstrap resamples groups (or units) and recomputes the adapter metric on candidate and champion holdout predictions. It runs in a Kaggle kernel, or locally under the light limits when the predictions are small. The P(better) rule and its rising bar stay the same. Built-in tabular metrics keep the fast Rust path.
6. **Holdout reuse budget and a sealed vault.**
   - The harness sets aside a vault when it installs a split, 20% of the holdout units by group, that no experiment is scored on (built, `vault.rs`).
   - Every comparison on the working holdout is counted per epoch, and the acceptance bar rises with the count (built).
   - Final picks are checked on the vault against the runner-up (built). Not built: confirming a champion promoted after more than N comparisons (default 200) on the vault, and demoting on a confirmed vault gap.
7. **Hidden-test competitions** (a code competition, or a visible test far smaller than train): the score kernel also scores stress slices: each held-out group on its own, and the units most unlike train by `features`. The worst-slice score goes on the result card and into the auditor's brief.

### 4. Kickoff flow

1. Onboarding reads the data listing, the sample submission and the evaluation text. The `kaggle` CLI covers pages that don't render.
2. A researcher run, Opus at high effort, writes the adapter from a template, plus a self-test.
3. The harness runs the self-test in a Kaggle CPU kernel:
   - `units` has no duplicate uids, and its keys cover at least 95% of units;
   - `metric` on sample-submission predictions is finite;
   - `to_submission` reproduces the sample's shape and ids;
   - the split rules in §3 pass.
4. The adapter gate shows the summary and the self-test numbers.

### 5. What stays the same

Exact-objective competitions keep their evaluator and audit salts. That is the same idea, competition code pinned by sha, already in place. LB probes, the probe budget and holdout-only finals stay as they are.

## Not in this design

- A type registry or per-type code paths in Rust.
- Downloading large datasets locally: the adapter runs in Kaggle kernels. Locally, only the self-test of small helpers runs under the light limits.
- Letting the adapter change during an epoch.

## Revisions after review

**A hole in today's tabular path came first.** Worker code ran in the same process as the score cell with the competition mounted, so the full train file, holdout labels included, was on disk. A path built at run time beats any lint, and the 3000-character tracebacks were a way out.

**Step 0, label isolation (built):**
- One harness "data" kernel per split epoch (`kit/isolate_job.py`, `isolate.rs`) writes the fit side, the holdout's features without targets, test, and the sample submission.
- Experiment kernels attach only that output, never the competition. Colab VMs download it instead of the competition.
- The kernel reports no holdout score. The harness scores the predictions locally (`rescore::score_holdout`), with the same metrics as the kernel, including multiclass logloss and string labels.
- It fails closed: nothing is pushed until the data kernel is ready, and after 2 failed builds experiments stop with the cause.
- A red-team test (`kernel::tests::e2e_label_isolation`) reads every file under the kernel's input and finds no holdout label. It also checks that the isolated score equals the unisolated one.

**Changes to the adapter design:**
- **A new scorer, not a migration.** `ScorerType::Adapter` is added and today's tabular path stays as it is.
- **Test-side keys.** The adapter adds `test_units()`. The split matches test's novelty mix, as the unseen-group share does today, instead of grouping everything. In CASMI, test mixes known-with-spectra, known-without-spectra and novel structures.
- **Dummy or tiny visible tests** (a visible test that is a dummy replaced on rerun, or tiny): shift and nearest-neighbour numbers are reported only when test is large enough, as `cv.rs` already does.
- **Opaque predictions.** The adapter supplies `save_preds`/`load_preds`. Blending stays off unless the adapter supplies `combine(preds_list, weights)`. Bank and finals work on stored prediction files.
  - Experiment kernels also keep their raw test predictions (`hk_test_preds.csv`, through `save_preds`).
  - Adapter blends run in a harness CPU kernel (`kit/adapter_blend.py`), never locally: the competition and the adapter data kernel are attached, the members' holdout and test predictions travel in the script (at most 8 candidates, the best by open holdout; skipped above 20 MB compressed).
  - Greedy equal-weight forward selection, at most 4 members, cross-fitted on 2 halves of the holdout groups: members chosen on half A predict half B and vice versa. The selection on all open units predicts the vault and test.
  - The harness scores the cross-fitted file locally and compares it with the best single member by the adapter's paired rule (unit bootstrap, or fixed resamples); a blend that wins goes through normal acceptance.
  - Final picks compare candidates on the open holdout units (the split minus the vault), not by holdout order: per-unit scores (`hk_unit_scores.json`) when every candidate has them, else the predictions themselves (numbers by Pearson, anything else by disagreement).
- **The metric is `unit_scores()` plus `aggregate()`.** Acceptance bootstraps unit or group scores in Rust as a plain mean. A non-decomposable metric (`DECOMPOSABLE = False`) is scored by the metric step (`kit/adapter_metric.py`) on B = 500 fixed half-samples of the holdout groups, without replacement so no unit repeats; a half-sample's spread matches the bootstrap's. The draws depend only on a seed set per split epoch and the unit set, so candidate and champion are scored on the same sets, and P(better) is the share of paired resamples the candidate wins (ties count half), against the same reuse-adjusted bar and 30-group guard. No bootstrap kernel.
- **The metric runs in the harness, never next to worker code.** It runs locally under the light limits when predictions are small, otherwise in a harness kernel. Workers never import the adapter's `labels()`.
- **Gating a model-written metric:**
  1. Pull and pin Kaggle's official metric notebook when one exists.
  2. Run an invariants battery: perfect predictions hit the optimum, constant and shuffled predictions land at baseline, scores don't change with unit order, and cutoffs truncate.
  3. Show the source next to the evaluation-page quote at the gate.
- **Statistics:**
  - Every paired bootstrap (rows, blocks, unit groups, fixed resamples) uses one rule: fewer than 30 resampled units raise the bar to P(better) >= 0.95, ties count half a win, and the reported interval is the 90% percentile interval.
  - The required P(better) grows with the number of comparisons in the epoch (best-of-K optimism), replacing the reuse counter.
  - The vault is a paired check for finals only. At a new split 20% of the holdout is sealed by whole block or group: tabular rows move to `vault_labels.csv`; adapter splits list the sealed uids in `vault_uids.json`, which the metric step leaves out of every score. At the final-pick gate each pick is compared on the vault with the runner-up (the best banked candidate that isn't a pick), by the same paired bootstrap: a pick ahead on the open holdout that loses on the vault with P >= 0.8 is flagged as holdout overfitting; a gain that only changes sign is flagged as a sign flip.
  - The bank's blend is judged out of fold: weights hill-climbed on 4 of 5 folds score the 5th (whole groups, or contiguous time blocks, when the split has blocks; label-stratified rows otherwise; repeated 5 times under 200 rows). The out-of-fold blend must beat the best single by paired bootstrap, and only its out-of-fold predictions go to acceptance. Test weights are refitted on the full holdout afterwards.
  - Blending covers every metric (`blend.rs`, wave-2 E1). See "Blending by metric" below.
  - LB fidelity is a per-probe interval check sized by the public split, not a rank correlation.
  - Adversarial AUC and nearest-neighbour distances are reports, not gates. The `dedup` key is the hard check.
- **Notebook-only competitions with no labels** declare it, and run as `LbOnly` under the probe budget.
- **External data** sources are listed by the adapter, and their overlap with holdout and test is reported.
- **Stress-slice scores go to the auditor only,** never to workers.

## Blending by metric (wave-2 E1)

`blend::blend_kind` picks the space from the metric:

| Metric | Space | Members need | Output |
|---|---|---|---|
| rmse, mae, rmsle, mcrmse | linear; weights shared across targets | preds | values |
| logloss, binary | logit (clamped at 1e-6) | preds | sigmoid |
| logloss, multiclass | per-class probabilities, shared weights, rows renormalised | preds | probabilities |
| auc | rank average (no logit option: AUC uses ranks only) | preds | ranks |
| accuracy / F1, binary | logit of P(positive); weights fitted on logloss, then a harness threshold tuned on the metric | `predict_proba` | labels |
| accuracy, multiclass | probabilities; weights fitted on multiclass logloss, then argmax | `predict_proba` | labels |

- **`predict_proba(model, x)` is optional.** Old solutions keep working: `predict()` still produces the scored labels.
  - Binary: shape (n,) or (n, 2), giving P(larger label); multiclass: (n, n_classes) in `hk.classes(y)` order.
  - The score cell calls it only for accuracy/F1, checks the shape (binary and multiclass separately), and writes `hk_holdout_proba.csv` (every holdout row, vault included) and `hk_test_proba.csv`.
  - A failure goes to `proba_error` in the result and never fails the run. The bank records both files (`BankRec.holdout_proba`, `test_proba`).
- **The harness owns thresholds, and they are out of fold.** Inside each fold the weights are fitted on the other folds, then the threshold (a 200-point quantile grid plus 0.5) on the same rows; both are applied to the held-out fold.
  - The best single member is thresholded out of fold the same way, so threshold tuning alone never counts as blend gain.
  - When blending adds nothing, the best member with its out-of-fold threshold is still a candidate (a one-member output) if its out-of-fold score beats both its own labels and the champion's point score. Normal acceptance then decides.
  - The test threshold, like the weights, is refitted on the full open holdout after acceptance.
- **Stacker:** a non-negative L2 model with a free intercept (ridge on values; logistic on logits, or on ranks for AUC). λ comes from {0.1, 1, 10, 100} by an inner 3-fold split inside each outer fold, so its score is nested out of fold.
  - It runs only with one output column, 3 to 20 members and at most 200,000 rows, and never in code competitions (the package applies weights only).
  - It replaces the blend only if it beats the blend out of fold by paired bootstrap (P >= 0.8).
  - Trying it is a second selection step: the blend-vs-best-single check then needs the bar of 2 comparisons (0.83), and the choice is recorded as an extra comparison for the epoch (`comparisons_extra.jsonl`, counted by `epoch_comparisons`).
- **Members** exclude earlier harness blends by a blend-only predicate (`bank::is_harness_blend`: the idea starts with "harness blend"). Reruns and reseeds stay members.
- The same recipe (members, weights, threshold) is never compared twice.
- **Code competitions:** the blend spec gains the rule (`mean`, `rank`, `logit`, `prob`, `threshold`, `argmax`), the threshold and the classes. The package cell calls the members' `predict_proba` for the label rules.

## Build order (revised)

| # | Step | Size | Must hold before it ships |
|---|---|---|---|
| 0 | Label isolation for the tabular path | M | Done: red-team test finds no label; scores unchanged |
| 1 | Adapter contract, `ScorerType::Adapter`, official-metric pull, invariants, self-test kernel, adapter gate | M | Adapters for two real non-tabular competitions pass; metric matches the official one on fixtures |
| 2 | Split on keys: `test_units`, novelty-mix matching, `dedup` hard check, shift reports gated on test size | M | Dummy test detected; 0 duplicate keys across the holdout line |
| 3 | Score kernel on the adapter: prediction codec, predictions stay on Kaggle, blend only with `combine()` | M | Step 0's red-team test passes for adapters too |
| 4 | Acceptance from unit/group scores; comparison count raises P(better); 30-group guard | S | Built: same decisions as today on tabular fixtures |
| 5 | Vault for finals, paired pass/fail | S | Built: the paired comparison's CI is shown at the gate |
| 6 | Per-probe LB interval check | S | Public split size known or asked at kickoff |

## First-draft build order


1. **Adapter contract and a built-in tabular adapter**, with today's behaviour bit-for-bit (tests: titanic and every existing fixture pass unchanged).
2. **The split job on adapter keys**, with leakage, shift and vault checks.
3. **The score kernel on the adapter**: load, check, metric, submission and stress slices.
4. **Group-bootstrap acceptance** for adapter metrics, and the holdout reuse counter.
5. **Kickoff:** the researcher writes the adapter, the self-test kernel runs, and the adapter gate opens.
6. **Metric fidelity tracking** over LB probes.
