## 0.1.37

Fewer things that need you:

- **Earlier work is approved in the app.** After `hk prior-work import` reads your earlier work, a gate opens in the app and Slack ("Use it" or "Discard"). It no longer takes a CLI command.
- **A hand-edited adapter no longer stalls a competition.** If adapter.py changes after you approved it, the harness keeps your edit as `adapter.edited-<time>.py`, puts the approved version back, and tells you. Experiments keep running.
- **The champion carrier turns itself back on.** If its dataset was ever read back as public, the carrier stays off and re-checks every hour. Once you make the dataset private on kaggle.com, it comes back on by itself. You no longer edit a state file.
- **The Overview header says "N working · M waiting".** A loop that is held no longer counts as running.

Adapter competitions (like CASMI) now work end to end:

- **Workers get a real data card and a local sample.** The data kernel writes a description of what the adapter's loaders return and a small sample of fit units. Workers can run their solution locally on it (`$HK_PY _sample/run_local.py`) before the smoke kernel.
- **Placeholder solutions are refused.** A `fit`/`predict` (or `build`) that only raises is sent back to the worker, never run or submitted.
- **Adapter solutions can be packaged and submitted.** The submission notebook retrains in the notebook with the same seeds as the experiments and writes the submission file.
- **Smoke runs cut the holdout by unit**, so several input rows per unit (for example spectra per molecule) no longer get mixed up.
- **A scoring error on the harness's side is retried** (5 tries, one notice), not blamed on the worker.

Nothing stalls quietly any more:

- **Repeated errors never loop forever.** The same lane error 3 times frees the lane and puts the idea back. A strategist that keeps failing is skipped for an hour while queued ideas keep running. A loop error 3 times in a row opens a card (Retry now / Pause).
- **New cards for the things only you can decide:** a kernel that came back public, a data kernel whose automatic rounds all failed, a kickoff that failed its automatic retries (10 min, 30 min, 2 h), and an unused preference (Retire / Keep).
- **A worker crash on the harness side puts the idea back in the queue** instead of marking it done.
- **Colab:** an unanswered Colab card expires after 6 h and the run goes to Kaggle. Colab jobs that never start are capped at 6 tries. Adapter and code competitions no longer wait for a Colab machine they can't use.
- **Fallback picks follow the same rules as the normal pick.** Research ideas waiting on a licence card are skipped and don't count as work in the queue.
- **The kickoff refuses a task type the loop can't run**, instead of quietly treating it as binary.
- **The plan's review date now checks the kill criterion.** If the bet failed, the strategist proposes a new plan.

New:

- **Stop experiment.** A Stop button on a running experiment (on the Live tab and in the experiment drawer). It stops the worker, frees the lane, releases GPU and Colab holds, writes no result, and puts the idea back in the queue without counting it as a failure.
