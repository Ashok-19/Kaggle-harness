# Live end-to-end test (2026-11-29)

The harness was driven through the whole workflow from the app, against a real, isolated test service (`hk-e2e`). The scope was approved by the user: a fresh spaceship-titanic kickoff, up to 3 real submissions, Slack on, and an autonomous run of about 3 hours. The real `hk.service` was never started, and the `titanic` and `gq` workspaces stayed paused throughout. The tooling and how to rerun it are in `crates/hk-app/scripts/e2e/live/`.

## Outcome

- **Autonomous loop:** 3.5 h (10:15–13:45 UTC) and 52 experiments.
  - 44 were scored.
  - The 5 `worker_failed` rows are 4 from before the restart fixes plus 1 deliberate stop.
  - The 3 `score_mismatch` rows date from before the spot-check fix.
  - 19 audits, 3 research questions and 2 plan changes (1 vetoed).
- **Champion:** e0044, holdout 0.8206. The first champion, e0008, had holdout 0.7913.
- **Submissions:** 3 of 3, every one through a gate.

  | Experiment | Route | Holdout | LB |
  |---|---|---|---|
  | e0008 | app approval | 0.7913 | 0.78279 |
  | e0018 | automatic probe | 0.8131 | 0.80079 |
  | e0015 | Slack button | 0.8102 | 0.80196 |

  A wrapper around the Kaggle CLI logged every submit and refused anything beyond 3.
- **Service:**
  - 28 MB resident.
  - Restarted cleanly after 8 upgrades from the app, 1 drain and stop, and 3 `kill -9` crashes.
  - The test home used 253 MB, of which 229 MB is the Python 3.13 environment.
- **Tests after the run:** see the last section.

## Steps

All steps were driven through the app's script hook (`--features e2e`), except the hard crashes (`kill -9`) and the limits, usage and notify settings. Those three settings were set over the control socket because the hook has no step for them; the app's own screens for them were tested earlier against the mock.

| Step | Result |
|---|---|
| S1 setup wizard; S3–S4 start paused, release, stop, start | pass |
| S5–S8 kickoff: composer, onboarding, interview, draft, approval refused without ticks, held 60 s with undo, approve | pass after fixes 5 and 10 |
| S9–S10 autonomous loop | pass after fixes 16–19 and 34 |
| S11 gates: reject, approve + undo, real submission, plan veto, automatic probe | pass |
| S12 stop a worker from the worker strip | pass |
| S13 pause and resume | pass |
| S14 compute limits reach the worker's scope | pass |
| S15 usage pacing pause and resume | pass after fix 33 |
| S16 drain and stop, start paused, upgrade (×8) | pass |
| S17 `kill -9`: mid-kernel, mid-worker, while held | pass |
| S18 git to a local bare remote, pushes on champion, submission and LB | pass after fixes 13–14 |
| S19 Slack: test message, test gates by button, `/hk gates`, `/hk status`, a real approval by button | pass after fixes 36–37 (rechecked by the user) |
| S20 endgame: final deadline from the app → final-pick gate → rejected; nothing submitted | pass |
| S22 teardown | pass |

## Findings

| # | Step | Finding | Status |
|---|---|---|---|
| 1 | S1 | Python check ran `hk-e2e py show` without `--instance`, so it showed the real home's py313 | fixed (checks.rs) |
| 2 | S7 | `kickoffs` list (sidebar and dropdown source) kept stage "onboarding" while the kickoff was in the interview | not a bug: the dump ran before the list refresh landed; later screens show it current |
| 3 | S7 | Coverage labels show "Cv", "Gpu budget" (title-cased keys) | fixed (`coverage_label`, test) |
| 4 | S7 | "1 answered so far" next to 3 preselected answers is confusing | fixed: "N answers from earlier rounds", hidden at 0 |
| 5 | S8 | "Automatic LB probes on, at most 1 a day" compiled to daily_submission_cap=1, so probes = cap - reserve = 0 and the whole competition was capped at 1 a day | fixed: `autonomy.max_probes_per_day` (model, ops, package, directions, kickoff contract, interviewer prompt, proto, app editor) and a direction-lowered cap is must-confirm |
| 6 | S8 | Title bar says "All paused" when no competition is approved yet | fixed (needs at least one approved competition) |
| 7 | S16b | Upgrade from the app works (new binary, new pid) | pass |
| 8 | S6b | Crash restart: systemd restarts in ~10 s, NRestarts=1 | pass (crash landed after the draft finished) |
| 9 | S1 | GitHub check warns only because the test app runs with a scratch XDG_CONFIG_HOME | test artifact |
| 10 | S8 | After rejecting a kickoff, starting the same competition again silently resumed the rejected state (nothing happened, no error) | fixed: start after a reject archives the old interview/draft to `kickoff/rejected-<ts>/`, keeps the onboarding facts and starts fresh (test `restart_after_reject`) |
| 11 | S8 | Reject from the app works (stage rejected, gate rejected) | pass |
| 12 | S8 | Kickoff approval: untick refusal, held 60 s with undo, re-approve applies; loop starts within 1 s | pass |
| 13 | S18 | Linking to an empty remote (no branches) failed "remote has no default branch" | fixed: `harness` starts as an orphan branch (test `link_to_an_empty_remote`) |
| 14 | S18 | Hourly push before the orphan branch had a commit failed ("src refspec HEAD does not match any") and started a backoff | fixed: nothing to push yet is not a failure |
| 15 | S16b | Upgrade killed the onboarding researcher mid-run; it was recorded `research_empty`, which closed the onboarding question for good | fixed: a run that never finished and produced nothing is `interrupted` (question stays open, re-asked, closed after 4 runs); open onboarding questions are re-picked |
| 16 | S9 | Spot check re-scored every run as 0.000000 (labels True/False vs predictions 0/1) → every experiment `score_mismatch`, nothing could ever become champion | fixed: boolean labels normalised in `rescore::score_one` (tests) |
| 17 | S16b | Upgrade: a lane dispatched while the service was stopping was recorded `worker_failed` ("the supervisor is stopping") | fixed: requeued, no ledger row |
| 18 | S16b | Race: the loop read a lane at Worker, our own worker task moved it to Smoke, and the loop then marked it "interrupted by a harness restart" and failed it | fixed: re-read the lane before judging; a real restart interruption requeues with no ledger row (test updated) |
| 19 | S16b | Workers killed by a service stop were recorded `worker_failed` (ideas burned) | fixed: worker end while the service is stopping → interrupted, requeued |
| 20 | S9 | Submission file uses True/False as Kaggle expects (kit converts) | pass |
| 21 | S14 | Lowered default profile (1 core, 2 GB) reached the next worker's scope (CPUQuota 1s, MemoryMax 2 GiB); restored | pass (live resize of a running scope not observed: the scope ended first) |
| 22 | S14 | "1 cores" in the limits text | fixed |
| 23 | ops | The service's stdout/stderr (the loop's progress, "no LB probe" reasons, errors) went only to journald, which keeps nothing on this machine: no operational log at all | fixed: `logfile::capture_stdio` tees fds 1/2 into logs/hk.log as well (verified: loop lines now in hk.log) |
| 24 | S11 | Auto probe for the first champion opened g003 [auto]; the no_submit switch refused the submit and the gate stayed open for the user | pass |
| 25 | S11b | Approve → held "applies in 60 s" → Undo → gate open again | pass |
| 26 | S11c | User approval applied: submitted (wrapper count 1/3), LB 0.78279 read back, submission + LB pushed to git | pass |
| 27 | S11d | Plan change g004 vetoed from the app | pass (the script's "first open gate" hit it; plan-change proposals were reasoned from the spot-check bug, so vetoing was right) |
| 28 | S12 | e2e hook had no step for the worker strip's Stop… | fixed: `press worker.stop RUN [SLUG]` |
| 29 | S11 | An auto-probe gate that falls back to the user kept "[auto]" and via=auto, so a later user approval counted toward max_probes_per_day | fixed: `ops::hand_to_user` (test `auto_probe_fallback_is_a_user_gate`) |
| 30 | S12 | Stop from the worker strip: confirm text, worker gone in seconds, row "stopped by the user (via app; idea requeued)", idea re-dispatched as e0016 | pass |
| 31 | S13 | Pause from the app: 0 events in 5 min; resume restarts the loop | pass |
| 32 | S15 | Share 5%: governor_pause within one tick; overview shows "waiting: usage pacing" | pass |
| 33 | S15 | Restoring the share did not resume for up to 10 min (the loop slept between governor checks) | fixed: `usage.set` wakes every loop (verified: dispatch resumed within seconds) |
| 34 | S10 | Acceptance bootstrap scored accuracy with True/False labels vs 0/1 predictions as 0 for both → gain 0, P 0.5 → no experiment could ever beat the first champion (e0015 0.8102 vs champion 0.7913 rejected) | fixed: labels normalised in `accept::build_col` (test); twins agreement normalised too |
| 35 | S19 | Slack: test message, two test gates decided by button, `/hk gates` + Approve g006 → real submission (LB 0.80196), `/hk status` | pass |
| 36 | S19 | `/hk gates` put every gate's buttons in one flat row under the list (hard to match to gates) | fixed: one section + its own button row per gate, ≤ 20 shown (test) |
| 37 | S19 | User report: the `/hk gates` buttons stayed live after a tap; a second tap only said "already approved" | fixed: a tap on the list replaces it with a fresh list led by what happened; decided gates drop out (test `list_buttons_refresh_the_list`) |
| 38 | S19 | While no_submit was lifted for the Slack approval, the new champion e0018's auto probe submitted (LB 0.80079): correct per contract (probes on, ≤ 1/day) but it used the 2nd of the 3 approved submissions; the user's g006 was the 3rd | note: the cap of 3 is reached, wrapper refuses more |
| 39 | S19 | Recheck by the user: list refreshed after Reject g007, gate rejected | pass |
| 40 | S17 | kill -9 of the main pid: systemd restart ~12–25 s; lanes in kernels continue; a worker killed mid-run → exp_interrupted, no ledger row, idea requeued | pass (duplicate exp_interrupted event removed) |
| 41 | S16 | Drain and stop from the app; Start paused | pass |
| 42 | S17/G08 | kill -9 while started paused: restart comes back held ("a saved hold"); release from the app asks to confirm (loops start spending) | pass |
| 43 | S16 | After Release the service line still said "started paused: nothing is dispatched" | fixed: the line follows hold/release events (test) |
| 44 | S20 | Final deadline set from the app's competition settings to T+71h: final-pick gate g012 opened at once ("Nothing is submitted unless you approve", default none); rejected from the app; nothing submitted; deadline restored | pass |

## Known limits (not fixed)

- **Live resize:** shrinking a *running* worker's scope when limits change was not observed live; the scope ended before the check. The new-scope path passed, and the resize is unit-tested.
- **Script hook gaps:** it has no steps for limits, usage or notify settings. Those were driven over the control socket.
- **e0001's lost champion:** e0001's 0.8102 (LightGBM) was never champion, because its run predates the spot-check fix. Scored rows are not re-scored after a fix.
- **Two Claude sessions at once:** the e2e instance has its own slot lock directory, so its 3 Claude slots add to the real service's 3 if both run at once.

## Tests after the run

`cargo test --workspace` passes: 403 harnessd tests (14 live tests ignored), 132 hk-app, 49 hk-ui and 14 hk-proto. The release builds of `hk` and `hk-app` (without the `e2e` feature) have no new warnings, and the `.deb` was rebuilt: `target/debian/kaggle-harness_0.1.0_amd64.deb`, 11.1 MB.
