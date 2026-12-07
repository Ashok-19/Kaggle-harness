## 0.1.50

The harness now catches, by itself, the kinds of problems that were found by hand on CASMI.

- **Fallback detector.** A run that reproduces a public notebook is checked against the notebook's needs before it counts:
  - If its predictions are identical to an earlier run on the same split, it measured nothing new. The row is marked "fallback": never promoted, banked or counted as an attempt of its family.
  - If it ran a GPU notebook on CPU, or used most of a timeout below the notebook limit, the harness queues one correction rerun on the GPU or at the full time limit. That's at most one per notebook and cause. A correction that is still a fallback is reported and not retried.
  - The check reads the run's settings, not log text, so a library printing "falling back" doesn't trigger it.
- **Starved ideas go first.** An idea that has waited 12 hours while two newer ideas ran moves to the front of the queue. Ideas requeued after their own failures are excluded.
- **Pre-push check.** A full run that reproduces a GPU notebook is never pushed on CPU unless its idea allows CPU, and a CPU reproduction gets the notebook time limit.
  - The notebook's own GPU setting now beats the code heuristic when picking the accelerator.
  - "Re-run" in the app sends a GPU notebook's reproduction to the daemon (GPU), like `hk rerun`.
  - A refused push, or a run with no GPU quota left, no longer counts against the idea's family.
- **Self-audit every 6 hours.** The daemon checks its own recent work: past fallbacks, starved ideas, and kernels in flight on the wrong accelerator. It sends one notification listing only what's new, and nothing when there's nothing new. It uses no Claude and makes no Kaggle calls.
