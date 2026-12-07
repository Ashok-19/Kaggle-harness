## 0.1.56

**Holdout leaks through public inputs are now caught in code.** The holdout is carved from the competition's train set. A public dataset, model or notebook output built from the full train set contains the holdout's answers, so a run that mounts it can win acceptance on memorised data. Until now only the AI auditor watched for this.

- **Scan.** Every public input an experiment mounts is scanned once per split by a harness CPU kernel (no internet). It searches the input's files for the holdout's answer keys: unit ids and label strings unique to one unit, such as InChIKey14. It reads raw bytes and unpacks gzip, zip and parquet, so keys inside CSVs, JSON and pickles are found.
- **Provenance.** A notebook output whose producer kernel mounted this competition is marked tainted.
- **Verdicts.**
  - **Tainted:** the input holds ≥ 5% of the holdout's own unit ids, or ≥ 5% of the answers of holdout units that are in no public library. Neither can be there unless it saw the train set.
  - **Unknown:** no hit, but most of it is model weights or unreadable.
  - **Clean:** otherwise. Hits on public-library molecules are legitimate lookup that the test set offers too.
- **Masking.** The holdout units a tainted, readable input contains are left out of acceptance, for the candidate and the champion alike. The card shows how many were masked.
- **Provisional runs.** A run is provisional when one of its inputs is unknown, is still being scanned, or is tainted in a way that can't be masked, or when fewer than 300 clean units (40% of the holdout) are left. It is scored and banked, but never becomes champion or a final pick. If it would have been promoted, the harness opens an LB probe on **your** submit gate.
  - **Passes:** its LB/holdout transfer is at least 0.8× the worst clean run's. It then becomes champion if the champion it was compared with still holds.
  - **Fails:** it is marked leaked and its inputs tainted.
  - **No clean run has an LB probe yet:** it waits, and you're told.

**Limits.** Key search needs label keys: adapter competitions, or holdout ids of 8+ characters. On tabular competitions with short numeric ids, an input is judged by provenance and model-weight share only, and isn't masked.
