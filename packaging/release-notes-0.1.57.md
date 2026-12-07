## 0.1.57

**The leak guard is now the same on every competition.** 0.1.56 keyed its strongest rule on one adapter's label value, searched only for ids of 8+ characters, and masked only on the adapter path. So tabular competitions got almost no protection. That's fixed:

- **The test set is the control.** A public source shared with the competition (an open library or dataset) holds test data as often as holdout data. An input built from the train set holds the holdout's and not the test's. An input is tainted when it holds the holdout's **rows** or **ids** clearly more often than the test's: the hit rates differ by more than 5 points, and the holdout's is more than twice the test's.
- **Rows are fingerprinted generically.** The scan kernel reads the competition's `train_file` and `test_file`. In every table inside an input that shares at least half the feature columns (matched by name, case-insensitive), it fingerprints rows on the shared columns. Numbers are rounded to 6 decimals and text is stripped. It then counts holdout rows and test rows found. This works for CSV, TSV, parquet and feather, with any id format.
- **Ids are checked against the test's ids.** An id-keyed table that covers train and test alike stays clean. One that holds only train ids is tainted.
- **No competition-specific label values.** The rule that read the adapter's `novelty: unseen` label is gone. Unit labels unique to one unit (from any adapter) are still searched, but only to mask, never to taint.
- **Masking works on tabular competitions too.** Leaked rows leave the comparison for both runs, and the card shows how many.
- **Scope.** It runs on every competition judged on a holdout (tabular and adapter). Exact-objective and LB-only competitions have no holdout to leak, so the scan doesn't run there.
- **Rescans.** Results from 0.1.56's scan script are redone with the new rules.
