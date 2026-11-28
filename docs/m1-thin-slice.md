# M1 thin slice (S1)

S1 is the shortest end-to-end path through the M1 design: one competition, one experimenter worker, one Kaggle job, a score computed by the harness, a ledger row, and a gated leaderboard probe. Everything else in M1 is added on top of it in S2. It is developed on Titanic, a closed-to-prizes competition with a known leaderboard, and first run live on Google Quantum Circuit Compilation.

## In scope

| Piece | What S1 does |
|---|---|
| Workspace | `~/.local/share/kaggle-harness/comps/<slug>/` (or `$HK_HOME`). JSONL files plus `state.json`. No SQLite yet. |
| Contract | `hk comp new` writes `comp.json` (machine-readable contract) and `mission.md`, and opens the `mission` gate. Fields are given on the command line; onboarding automation is S2. |
| Split | `hk split` runs a harness-owned CPU kernel that builds the holdout and folds and returns the id lists, the holdout labels (harness-only) and a small labelled sample from the non-holdout rows for local tests. All of it is hash-pinned in `split/`. |
| Kit | `kit/hk_kit.py`: loading with the holdout labels dropped, folds, seeding, metrics, output conventions. Inlined into the kernel script by the harness, so no dataset upload is needed in S1. |
| Score cell | `kit/score_cell.py`, appended by the harness after the agent code. It reloads the labels itself, scores the holdout with its own metric code, and prints one `HK_RESULT {json}` line with the score and a prediction hash. |
| Lint | Python syntax check plus a leakage lint: agent code may not touch `/kaggle/input`, the score cell or kit internals. |
| kjobs | One Kaggle CLI client: concurrency cap, transient-error retry, private-only pushes with read-back, per-kernel polling with backoff, output fetch, quota, submit, submission list. |
| Engine | Spawns `claude -p` inside the bubblewrap jail with generated settings, hooks and system prompt; parses stream-json; fail-closed check on `system/init`; records usage and rate-limit events; resumes the same session to debug. |
| Worker interface | `hk mcp`: a stdio MCP server inside the jail that forwards to a Unix socket served by the running `hk` process. S1 tools: `goal_show`, `plan_show`, `ledger_query`, `result_card`, `experiment_submit`. |
| Step cycle | `hk step <slug> --idea "<text>"`: experimenter writes `work/<exp>/solution.py` → lint → smoke kernel (subsample) → full kernel → debug by resume on failure (bounded) → result card → ledger row → champion update. |
| Spot check | Every champion candidate: download its holdout predictions and re-score locally against `split/`. |
| LB probe | `hk submit <slug> <exp>` opens a gate; `hk gate approve` submits through kjobs and records the CV/LB transfer point. |
| CLI | `hk comp new/status`, `hk split`, `hk step`, `hk rerun`, `hk ledger`, `hk jobs`, `hk gate list/approve/reject`, `hk submit`, `hk debug context`. |

## Deferred to S2

Strategist, auditor, idea queue with reserved user share, tombstones and the server-side gate, plan diffs with veto timeout, intel lane, research lane, the long-running daemon and loop clock, governors, automated onboarding (rules, EDA, shift-mimicking holdout), package jobs for code competitions, split stored as a private dataset for large competitions.

## Kernel script layout

```
# === hk config ===      HK_CONFIG = {...}   (comp, columns, metric, mode, exp id, split as base64 gzip JSON)
# === hk_kit vX ===      kit source
# === agent solution === work/<exp>/solution.py, unchanged
# === hk score cell ===  score cell source
```

The agent implements, in `solution.py`:

```python
def fit(train, unlabeled):   # train: labelled DataFrame (holdout rows removed); unlabeled: holdout + test features
    ...                      # returns any model object
def predict(model, features):  # returns predictions aligned with features' rows
    ...
```

`fit` gets the labelled training rows with the holdout rows removed, and `unlabeled` (features of holdout rows + test rows, concatenated, no labels) for transductive use. `predict` must return submission-ready values for the target column(s): one value per row for a single target (class labels for accuracy/F1, probabilities for AUC/logloss, numbers for regression), or a 2-D array / DataFrame with one column per target.

## Kit API (`import hk`)

The kit is importable as `hk` both in the kernel and locally.

| Name | Meaning |
|---|---|
| `hk.ID_COL`, `hk.TARGET_COLS`, `hk.TASK`, `hk.METRIC`, `hk.DIRECTION`, `hk.SEED` | Contract values. |
| `hk.MODE` | `"local"`, `"smoke"` or `"full"`. |
| `hk.folds(df)` | Fold index (numpy int array) for each row of `df`, looked up by id from the pinned split. Use it for internal CV. |
| `hk.score(y_true, y_pred)` | The competition metric (same code the score cell uses). |
| `hk.seed_everything(seed=hk.SEED)` | Seeds `random`, `numpy` and, if importable, `torch`. |
| `hk.report(**kv)` | Record small facts (e.g. internal CV mean/std, n_features). Printed as `HK_REPORT {json}`. |
| `hk.time_left()` | Seconds left in the run budget (approximate). |

## Local test

`work/_sample/` holds `train.csv` (labelled, non-holdout rows only), `test.csv` (features) and `run_local.py`. A worker checks its solution with `python3 _sample/run_local.py <exp>/solution.py` from `work/`. This runs `fit`/`predict` on the sample, checks shapes, dtypes and NaNs, and prints an internal-CV score. It never sees holdout labels.

## S1 status (2026-11-28)

Built and run end to end on Titanic. 34 unit tests pass, and the real-call tests (`--ignored`) for kjobs and the engine passed.

| Run | Result |
|---|---|
| Split kernel | 50 s on CPU. 179 holdout ids pinned (sha in `state.json`); local sample has 712 rows and 0 holdout overlap; the local config carries no holdout ids. |
| e0001 baseline | Worker (Sonnet medium): 4 turns, ~2k output tokens. Smoke 46 s, full 48 s, both CPU. Holdout 0.79330, re-scored locally to the same value with a matching prediction hash. Champion. |
| e0002 (parent e0001) | Built on the parent as briefed (ticket-group size, out-of-fold surname encoding). Holdout 0.79330, gain +0: banked, not promoted. |
| LB probe 1 (e0001) | Scored **0.00000**: the score cell wrote labels as `0.0`/`1.0` while the sample submission uses integers, so Kaggle counted every row wrong. The point was invalidated (`lb_invalidated` event). Fix: the score cell now casts each submission column to the sample submission's dtype and fails if integer labels are expected but predictions aren't integral; the e2e test checks it. |
| e0003 = `hk rerun e0001` | The same code re-run with the fixed score cell, no worker. Same holdout 0.79330 and the same prediction hash (reproducible). |
| LB probe 2 (e0003) | **LB 0.75837** vs holdout 0.79330: first real CV→LB transfer point (gap −0.035; Titanic's public LB is about 209 rows). |

Found while building:
- Claude Code applies Read/Edit deny rules to path arguments of Bash commands, so the engine denies the entries of hidden dirs except those leading to `work/`. The bubblewrap tmpfs remains the real barrier.
- `~/.claude` must be writable for login and sessions, so the user's settings, hooks, plugins and `CLAUDE.md` inside it are re-mounted read-only in the jail.
- The `system/init` event has no hooks list. Leaked hooks are prevented by `--setting-sources ""` (confirmed with an RTK canary) rather than detected.
- A 179-row holdout moves in steps of 0.0056, so a single holdout comparison can't separate e0001 from e0002. S2's acceptance rule (repeated CV, paired bootstrap, minimum effect) is needed before promotions mean much on small data.
- The worker's notes reported a local CV of 0.847 while the kernel's `HK_REPORT` said 0.834. Worker-reported numbers stay notes; only harness-computed scores enter the ledger.
