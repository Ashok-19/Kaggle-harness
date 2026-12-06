This release works through the December external review in two waves: correctness fixes across the harness, stronger validation and endgame handling, and a reorganised desktop app. Upgrade if you run 0.1.27 or earlier, then restart the service and the app.

## New

- **The app is organised around each competition.** Each competition has four tabs:
  - **Progress** (the ledger and the chart) is the first;
  - **Ideas & Plan** holds the ideas list, the plan and research;
  - **Live** has a slim rail of recent results;
  - **More** holds jobs and records.
  - **Needs you** (formerly the Inbox) collects decisions and alerts: the service down, idle or failing competitions, GPU quota.
  - **The experiment drawer** opens over any screen without leaving it.
  - **Settings › Compute** holds the compute profile, windows, Colab and pacing.
- **Final picks with endgame refits.** For each final pick, the card shows the refit's status, the vault score of the original and of the refit, and a recommendation. You choose Original or Refit for each pick. Final picks still never submit on their own.
- **Ensembling for every metric**, including blends for non-tabular (adapter) competitions and their final picks.
- **Steadier acceptance:**
  - seed noise is measured from paired reseeds;
  - a trust model for leaderboard probes;
  - a canary slice;
  - queued reseeds of champions scored under an older CV are dropped.
- **Better idea selection:**
  - novelty is judged on predictions, with a diversity quota;
  - a restart without a parent when ideas stall;
  - drift checks in code;
  - stricter matching against dead ends;
  - a tie-break that weighs cost.
- **Cheaper debug rounds (switched on in your settings):** after a kernel failure, the fresh session that fixes it runs on Haiku instead of Sonnet. In a 10-pair benchmark Haiku scored as well as Sonnet or better (mean +0.006 AUC). Your best experiments and flagged runs always get the stronger model. Turn it off with `hk tiers disable`.
- **Own engine by default for every role**, with code mode for the strategist and researcher. Your directions now also reach the experimenter.

## Fixed

- **Final-pick gate updates hung.** A lock taken twice deadlocked every update to an open final-pick gate.
- **Out-of-fold blends.** One bootstrap rule with fixed resamples. A vault for adapter competitions.
- **Number checks are signed.** Hidden HTML is stripped from tag stacks.
- **Safer state files:** unique temporary names, locked appends, and loud errors for malformed rows.
- **The own engine runs tools while the reply streams.** It bounds held results and the memory of Bash and Read.
- **Time-scheme smoke checks** keep the latest rows of every fold block.
- **App display fixes at large text sizes:** the chart legend and the ledger columns now grow with the font.
