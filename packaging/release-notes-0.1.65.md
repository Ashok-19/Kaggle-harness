## 0.1.65

**Heavy analysis on Kaggle now works on holdout and adapter competitions, without exposing holdout labels.** `kaggle_analyze` used to run only on exact-objective competitions. Workers elsewhere had no way to run a measurement heavier than a light local check before submitting.

- **Label-free data.** The kernel never mounts the competition. It mounts the harness's data kernel output at `DATA_DIR`: the fit rows with labels, the holdout's features without targets, and test. That's the same isolation experiment kernels use, through one shared helper.
- **Public inputs only once they're scanned clean.** An analysis prints what it reads, so the masking that guards experiment scores can't cover it. Declared inputs are attached only after their leak scan comes back clean under the current split. Others are listed as "not attached until their leak scan is clean", and their scan is queued.
- **No look-alike data.** `DATA_DIR` is the data kernel's own mount, never searched for. If it's missing, the script stops with a clear error.
- **Sessions.** The tool never builds the data kernel itself; it says when the data kernel isn't ready. One Kaggle session still always stays free for builds and runs.
- Exact-objective competitions work as before (the task champion attached). Other competition types get a clear refusal and don't see the tool.
