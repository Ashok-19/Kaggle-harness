Long-running agents: much higher turn and time limits. Upgrade if you run 0.1.24 or earlier, and restart the app.

## Changed

- **Max turns per session, raised to suit long autonomous runs:**

| Role | Before | Now |
|---|---|---|
| Experimenter | 40 | 300 |
| Strategist, fresh eyes | 40 | 150 |
| Auditor | 25 | 100 |
| Researcher | 25 | 150 |
| Light researcher | 25 | 100 |
| Adapter author, prior-work reader | 40 / 80 | 300 |

  The digester (3) and the kickoff helpers (2) stay small, since each is a single call by design. You can set any role from 1 to 2000 turns (was 1–500).
- **Time per run, raised:**

| Run | Before | Now |
|---|---|---|
| Worker rounds | 45–60 min | 3 h |
| Strategist and auditor runs | 40 min | 2 h |
| Research runs | 30 min | 90 min |
| Adapter author, prior-work reader | 150 min | 4 h |

- **What still bounds a run:**
  - the context ceiling, which restarts a long session from a checkpoint instead of letting it degrade;
  - the usage governor;
  - per-experiment limits on debug rounds and pivots;
  - the time limits above.
- **Old turn limits copied into gq's and titanic's settings were removed**, so the new defaults apply there too. Their model choices are unchanged.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.25_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.25_amd64.deb.sha256`.
