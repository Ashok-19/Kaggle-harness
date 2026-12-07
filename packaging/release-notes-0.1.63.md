## 0.1.63

**Faster leak scans.** The scan kernel hashed every row of every table with one Python call per row, and recomputed the holdout and test fingerprints for each table file. It now hashes rows vectorised (`pandas.util.hash_pandas_object` over the same normalised values) and computes the holdout and test fingerprints once per column set. A 2-million-row table now scans in seconds. The rules and verdicts are unchanged; inputs that were waiting provisional on a slow scan clear sooner.
