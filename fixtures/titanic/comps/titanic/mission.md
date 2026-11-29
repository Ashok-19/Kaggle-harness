# Mission: titanic

Objective contract. Approved by the user; agents cannot edit it.

| Field | Value |
|---|---|
| Competition | `titanic` |
| Target | dev run: prove the S1 loop end to end |
| Metric | accuracy (Max) |
| Scorer type | Holdout |
| Task | Binary |
| Id / target columns | `PassengerId` / `Survived` |
| Files | train.csv, test.csv, gender_submission.csv |
| Holdout | 20% of train, 5 folds over the rest, seed 42 |
| Daily submission cap | 10 (final 2 picks are always a user gate) |
| Deadline | not set |
| Experimenter | sonnet / medium, max 40 turns |

## Definition of progress

Holdout gain over the champion, scored by the harness, that transfers to the leaderboard. Each new champion family needs one LB probe. A strong holdout score with a large LB gap is an alarm.

## Out of scope

- none listed
