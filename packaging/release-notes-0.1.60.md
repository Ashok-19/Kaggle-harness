## 0.1.60

**A submission must come from the model the holdout scored.** A run could put its full pipeline through the holdout, run out of time, and fill the whole test set from a cheap fallback. The holdout score then said nothing about the submission. Only the AI auditor ever caught this. It's now handled in code, on every competition with a holdout (tabular and adapter):

- **The test pass runs first** in both kits. A solution that runs out of time, or warms up a cache, now hits the holdout pass. That pass is scored, so the run fails honestly instead of submitting something the holdout never measured.
- **Both passes are timed.** A run whose holdout pass took at least 60 s and whose test pass took under 0.15× the holdout's time per unit ran different code on the two passes. It becomes a `Fallback`: it's never promoted, banked or counted as a family attempt. The card and the event log give both timings. Holdout passes predicted in time-keyed batches are exempt, because their per-row time isn't comparable.
- **Exact-objective competitions** have no holdout, so the check doesn't apply there.
