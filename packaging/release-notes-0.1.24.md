Kickoff fixes for non-tabular competitions, and opt-in reuse of earlier work. Upgrade if you run 0.1.23 or earlier, and restart the app.

## Fixed

- **Competition ids with capitals work** (for example `enveda-CASMI26-…`). Kickoff no longer lowercases them, and every later call uses Kaggle's own spelling.
- **Non-tabular competitions go to adapters automatically.** That means competitions without train/test tables, with a metric outside the built-in registry, or with non-tabular data. Kickoff no longer demands tabular fields for them, and the adapter sets the metric and direction when you approve it.
- **A kickoff run without a terminal stops cleanly.** It used to re-prompt forever, wrote a 20 GB log, and answered interview questions with empty input, which picked the defaults. It now stops and waits for you in the app.

## New: earlier work, opt-in

- **`hk prior-work import <slug> <folder|git link>`** copies the text and code of your earlier work on a competition (git bundles in the folder are cloned). Data, models, media and agent instruction files are skipped.
- **An Opus reader records checked claims:** rules (licences, exclusions), facts and results, dead ends, unfinished ideas, and resources.
  - Each claim must quote its source file word for word, and the numbers in a claim must be in that quote.
  - Leaderboard maps, ablation probing and personal data are refused.
  - It reads in rounds until every key file (state, decisions, insights, data rules, results reports) is cited.
- **`hk prior-work list <slug>` to review, then `hk prior-work approve <slug>` to use them.** Nothing reaches an agent before you approve.
- **It never resumes where the old work stopped. In code:**
  - the old work's families count as already explored, so families it never tried go first;
  - while other ideas are queued, at most 30% of recent dispatches may go to the old families;
  - workers can read the old code (read-only) to reuse pieces, but a solution that is 90% or more an old pipeline file is refused once;
  - nothing from it becomes a champion, a parent or an automatic idea, and old dead ends never block anything.
- **Briefs:**
  - the strategist sees every kind of claim (at most 3 leaderboard numbers);
  - the researcher sees everything but leaderboard numbers;
  - the adapter author sees rules, facts and resources;
  - workers and the auditor see the rules only.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.24_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.24_amd64.deb.sha256`.
