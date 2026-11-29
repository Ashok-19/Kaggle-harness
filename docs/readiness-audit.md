# Readiness audit (commit d541fd9, 2026-11-29)

Question: what stands between the harness and "complete, ready to use, tested end to end" for this workflow, run entirely from the app:

open app → start service → competition URL plus goals → interview (≤ 5×4) → approve plan → days of autonomous work.

Method:
- Read the docs.
- Traced the code paths for every workflow stage.
- Grepped for `TODO|FIXME|unimplemented|todo!|stub|not built|mock only|later|placeholder|not yet|for now`.
- Ran `cargo test --workspace`.
- Inspected the live harness home (`~/.local/share/kaggle-harness`) and the systemd user units. These were read only; nothing was started or changed.

Paths are relative to the repo root. `hs/` means `crates/harnessd/src/` and `app/` means `crates/hk-app/src/`.

## 0. Facts about the current machine state that change the plan

| Fact | Evidence | Consequence |
|---|---|---|
| `titanic` is approved and **not paused**, with `auto_lb_probe` defaulting to true (cap 10, reserve 1). | `comps/titanic/state.json` `paused:false`; `hs/model.rs:316` | Starting `hk.service` now starts titanic's loop. A new audited champion is **submitted to Kaggle with no human approval**, up to 9 times a day (`hs/ops.rs:392-423`). |
| `gq` is paused and its git remote is linked to the user's GitHub repo. | `comps/gq/state.json`, `comps/gq/git.json` | The pause is saved and checked at discovery (`hs/serve.rs:294`). gq is not in the timer loop while paused, so there are no pushes. See G04 and G05 for the ways it can still be un-paused. |
| The last seven-day usage reading was **93%**; the window resets Wed 2 Dec 02:00 UTC. | `comps/titanic/state.json` `last_rate` | Pacing (share 0.8) holds every loop until the reset, so a real autonomous run before 2 Dec does nothing unless the share is raised. The reading includes the user's own interactive use, including sessions like this one. |
| The installed `~/.local/bin/hk` (`hk-0.1.0-c3e08465bc`, built 28 Nov 23:37) is older than `target/release/hk` (sha `fd21069ebf`, built 29 Nov 12:44). `hk-app` and the .deb are not installed. | `ls ~/.local/lib/hk`; `dpkg -l` | The unit would run stale code. The app can't tell, because the protocol version is unchanged (G13). |
| `journalctl --user` returns "No journal files were found". The journal is volatile (`/run/log/journal`, no persistent storage). | shell | The service logs only to journald (`hs/serve.rs:64-76`). The app's Logs dialog and its "Failed" journal tail will be empty or lost at reboot (G14). |
| The kickoff interview has **never run for real**: no `kickoff/` dir in any workspace. The lane dispatcher has never run live in a workspace either (no lane events in titanic). The titanic history comes from `hk step`/`hk run`. | `ls comps/*/kickoff`; titanic `events.jsonl` kinds | Steps 3–6 of the workflow are unexercised against a real service. |
| Tests: harnessd 368 passed, 14 ignored (live), 1 flaky failure (`ctl::tests::version_handshake_and_events`, a 2 s event timeout under load; it passed when re-run alone). hk-app, hk-proto and hk-ui: 164 passed. | `cargo test` | G44. |
| Every app xdotool script runs against `hk mock-serve`, which is read-only (`hs/api/mod.rs:261-268`). | `crates/hk-app/scripts/*.sh` | **No app write path has ever been exercised against the real service.** |

## 1. Gap list

Severity: **blocker** = breaks a user rule or the workflow; **major** = degrades a multi-day unattended run or makes it unsafe to test; **minor** = polish, docs, rare cases.

### 1a. Safety and user rules (gates, pause, spend)

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G01 | blocker | `hs/ops.rs:392-423`, `hs/model.rs:316`, `hs/daemon.rs:628-639` | Automatic LB probes open a submit gate and **approve it themselves** (`via: auto`) within cap minus reserve. The default is on. That breaks "submissions are gated". | Default `auto_lb_probe=false`. If the user wants it, make it an explicit per-competition opt-in that the approval screen shows in red. Until then, pause titanic before any service start. |
| G02 | blocker | `hs/daemon.rs:570-576` | If nobody answers the final-pick gate, the harness **submits the default finals itself at T-24h**. That breaks "finals are gated". | On T-24h, ping (Slack and desktop) and escalate, but never submit. Or make auto-finals an explicit opt-in recorded in `comp.json`. |
| G03 | blocker (code comps) | `hs/package.rs:700-728`, `hs/daemon.rs:619-626,1029-1045` | Code-competition package submissions open **no gate**; only the daily budget is checked. | Route `submit_code` through a `submit` gate like `ops::do_submit` (approved only by the user, or by G01's opt-in). |
| G04 | major | `hs/serve.rs:880-918`, `hs/serve.rs:156-166` | The 15-min login watcher un-pauses every slug in `auth_paused.json` once the login works. A **manual pause** of a competition that was first auth-paused is silently undone. The same applies to gq if Kaggle auth ever expires. | When the user pauses, remove the slug from `auth_paused.json` (in `ops::set_paused` with a `by_user` flag). Auto-resume only if `state.pause_reason == "auth"`. |
| G05 | major | `hs/daemon.rs:805-819`; `hs/main.rs` `hk run`; `act.reconcile` | Before the pause check, the loop step runs the entry check, reconcile (which can trigger an auto probe, `daemon.rs:781-797`) and the plan-diff auto-apply. `hk run <slug>` and `act.reconcile` ignore the pause. | Move the `paused` check to the first line of the step. Make `act.*`, `hk run` and `hk step` refuse a paused competition unless `--force`. |
| G06 | major | `hs/step.rs:770-776`, `hs/daemon.rs:48` (state.json read-modify-write) | Several tasks rewrite `state.json` with no lock, so a `comp.pause` written in between can be **overwritten** (a lost update). This could resume gq. | Keep `paused` in its own file (`paused.json`), or put one async mutex per workspace around every `state.json` writer. |
| G07 | major | no hits for `overage` in `hs/` (the `rate_limit_event` carries `isUsingOverage`/`overageStatus`, `hs/engine.rs:934`) | Nothing guards against **extra usage (overage) billing**. If the account has extra usage enabled, workers past the cap spend money. Kickoff and research calls skip the governor (G18). | Parse `isUsingOverage`/`overageStatus` in `usage.rs`. If overage is in use, pause every competition and ping. Add a doctor check that warns when overage is enabled. |
| G08 | major | `app/service.rs:139-149`, `hs/main.rs:1184` | "Start paused" sets `HK_SERVE_HOLD` only for the start. After a crash, `Restart=on-failure` brings it back **un-held** and it dispatches. | Persist the hold in `$HK_HOME/hold` (written by `--hold`, removed by `service.release`) and read it at start. |
| G09 | major | `hs/kickoff.rs:1810` | Must-confirm ticks (metric, CV, auto LB probes and reserve, GPU share, target) are enforced only when the app sends `confirmed`. A 👍 in Slack or `hk gate approve` on the kickoff gate skips them. | Reject a `kickoff` gate approval from Slack or CLI unless `confirmed` is complete. Or make Slack reply "open the app to approve the kickoff". |
| G10 | major (testing) | `hs/package.rs:700` | `HK_NO_SUBMIT` is honoured only by the package job. `ops::do_submit` and `ops::submit_finals` ignore it, so there is no code-level kill switch for safe tests. | Check `HK_NO_SUBMIT` (and a `$HK_HOME/no_submit` file) in `ops::do_submit`, `submit_finals` and `package` and refuse loudly. |
| G11 | minor | `hs/onboard.rs:890`, `hs/kickoff.rs:48` | The daily submission cap defaults to 5 when the page scan finds none, and it is not on the must-confirm list. | Add `daily_submission_cap` to the must-confirm list when its source is "default". |
| G12 | minor | `hs/ops.rs:195-197` | Gate ids are `len+1` with no lock, so two concurrent `open_gate` calls (the API plus the loop) can collide. | Take a per-workspace file lock in `open_gate`, or use a monotonic counter in `state.json` under G06's mutex. |

### 1b. First run, setup, upgrade

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G13 | major | `app/service.rs:38-50,160`; `hs/service.rs:412-455` | The app offers **Upgrade only on a protocol mismatch**, so a stale binary with the same protocol runs silently. `hk service upgrade` builds only `harnessd` (not hk-app), from `CARGO_MANIFEST_DIR`/`HK_SRC`, and needs a source tree and cargo. | Show "update available" when `hello.exe`'s sha differs from the newest `~/.local/lib/hk/*`, or from `/usr/bin/hk` after an apt upgrade. Add an "Install this build" action that runs `hk service install` from the app's sibling `hk`. Document the .deb upgrade path as the only supported one. |
| G14 | major | `hs/serve.rs:64-76`; `app/service.rs:116-131` | Logs go only to journald. On this machine the user journal is volatile and unreadable ("No journal files were found"), so the app's Logs dialog and the Failed tail are empty, and multi-day history is lost at reboot. | Also write a size-capped rotating log (`$HK_HOME/logs/serve.log`, 10 MB × 5). Add a `logs.tail` RPC the app uses when journalctl returns nothing. Mention `Storage=persistent` in install.md. |
| G15 | major | `app/` (no caller of `comp.settings.set`); `hs/api/config.rs:93` | The app cannot edit per-competition settings: daily cap, reserve, auto LB probe, deadlines, workspace cap, public-code policy, per-role model and effort. app-plan.md lists `comp.settings.set` in v1. That means G01 can't be switched off from the app. | Add a "Settings" tab to the competition's records pane, bound to `comp.settings.get/set` with `expect_rev`. Confirm on any increase in autonomy (app-plan UX rule). |
| G16 | minor | `docs/install.md:46-50` | The documented first run still begins with the CLI (`hk service install`). With only the .deb, the packaged unit (`ExecStart=/usr/bin/hk serve`) works without it, but then upgrades diverge from `~/.local/bin/hk`. | Pick one: either the app's wizard always runs Install (it already can, `app/service.rs:136`), or the packaged unit is the only unit. Update install.md to say the app does it. |
| G17 | minor | `app/app.rs:1631`; `hs/api/config.rs:576-601` | Slack "Save" always sends both channel and user, and an empty one is rejected. Team id, app id and digest time can't be set from the app. Command authorization needs team and app ids (`hs/socket.rs:90`). | Send only non-empty fields. Fill team and app id from `auth.test` during `slack.test` (check whether `notify.rs:753` already does this) and show them read-only. Add a digest-time field. |
| G18 | minor | `app/checks.rs:60-77` | The Claude check reads only `loggedIn`. It doesn't show `authMethod` or subscription type. The engine refuses `apiKeySource != none` at worker start (`hs/engine.rs:483`), so it is safe, but the failure arrives late. | Show `authMethod` in the wizard row. Fail if it isn't `claude.ai`. |
| G19 | minor | `docs/serve-kickoff.md` | Not documented: without `loginctl enable-linger`, logging out stops the user manager and therefore hk. That fits "never auto-start", but it surprises during multi-day runs. | One paragraph in install.md: stay logged in (screen lock is fine). Linger is the user's choice, and the harness never sets it. |
| G20 | minor | `hs/gitsync.rs:186-200,213-229` | A local `file://` or `/path` remote fails the privacy check (`is_private` needs a GitHub slug), so git sync can't be tested without a real GitHub repo. | Treat `is_local_remote` as private in `require_private`. |

### 1c. Autonomous loop: long-run stability and crash recovery

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G21 | major | `hs/wire.rs:298-341`, `hs/gitsync.rs:518-569` | **Push retry storm.** `push_due` stays true after a failed push (the timestamp is written only on success). The 5 s timer retries `gh` plus `git fetch`, appends `git_push_refused` and sends a notification **every 5 s** until fixed. A diverged remote or an expired `gh` login is enough. | Record `last_attempt` and back off exponentially (5 min → 60 min). Notify once per distinct error. |
| G22 | major | `hs/lanes.rs:222-235` vs `hs/step.rs:679,770` | Usage pacing ignores the lane experimenters' readings: `worker_task` keeps `wc.rate` in the lane but never calls `save_rate`. Lanes are the main dispatch path (`hs/daemon.rs:967,988`). Readings are also stored per workspace, though the allowance is per account. | Call `step::save_rate` in `worker_task`. Store the newest reading account-wide (`$HK_HOME/usage_reading.json`, newest `ts` wins) and use it in `governor_pause`. |
| G23 | major | `hs/step.rs:885-904`, `hs/daemon.rs:375-384` | Hitting the Claude usage limit mid-worker isn't detected. The worker is re-prompted up to `MAX_DEBUG_ROUNDS` and then recorded as `WorkerFailed`, **burning the idea**. | Detect `rate_limit_event.status=="rejected"` or the CLI's limit result. End the worker as `Interrupted` (idea requeued, no ledger row), save the reading, and let the governor wait. |
| G24 | major | `hs/kickoff.rs` (interview and plan calls), `hs/research/lane.rs` | Kickoff calls don't check the governor or record a reading. The research lane has its own 15% cap but uses the per-workspace reading. | Run the governor check before each kickoff `claude -p`, and save its reading (G22's account-wide file). |
| G25 | major | `hs/bank.rs:124-176`, `hs/step.rs:602-610`, `hs/engine.rs:786-844` | **Disk growth is unbounded.** Worker `transcript.jsonl`/`stderr.log`, `jobs/*/build`, `events.jsonl`, `ledger.jsonl` and `~/.claude/projects/*` are never pruned. `enforce_cap` measures the whole workspace but can delete only kernel outputs and **banked predictions**, so transcript growth erodes the bank. Nothing runs for exact-objective competitions. Estimate: 0.1–1 MB per run × 50–100 runs a day → 10–100 MB a day per competition. | Gzip transcripts of runs older than 24 h and drop them past N days (keeping result cards). Exclude the bank from the cap and count only prunable dirs. Run the cap from the supervisor's timer for every workspace. Prune `~/.claude/projects/<jail-cwd>` sessions after a run is committed. |
| G26 | major | `hs/kickoff.rs:1569,1677-1690,1785-1797`; `hs/serve.rs` (no kickoff resume) | A **crash during an interview round or plan draft** leaves the kickoff in Interview with no questions and no error. `waiting_for` is None, so the app shows neither "running" nor "waiting", and nothing resumes it. | At service start, call `kickoff::advance` for each kickoff in a working stage. In the app, show a "Resume" button when the state has no pending questions and no running op. |
| G27 | major | `app/model.rs:281-283,445-478` | `op.list` is never read. Long operations that were running before the app started or reconnected are invisible and can't be cancelled. | Call `op.list` in the connect batch (`app/model.rs:266-276`) and merge the result into the ops list. |
| G28 | minor | `hs/daemon.rs:859` vs `:869` | While the governor waits (possibly days), lane progress and kernel collection don't run, so finished kernels sit uncollected and GPU reservations aren't settled. | Advance lanes (no Claude needed) before the governor check, and gate only new Claude dispatches. |
| G29 | minor | `hs/limits.rs:309-394`; `hs/family.rs:201`, `hs/provenance.rs:250`, `hs/lint.rs:158`, `hs/context.rs:178` | When a time window closes, workers are only resized. Lowering `MemoryMax` below current use will OOM-kill them. Python helpers outside scopes run with no limits. | Before shrinking memory, checkpoint-stop workers (requeue). Run helpers through the same `systemd-run --scope` wrapper with the current profile. Done differently: see [adaptive-compute.md](adaptive-compute.md) (the slice holds the profile; the controller holds, clamps and evicts with requeue; helpers run in budgeted helper scopes). |
| G30 | minor | `hs/daemon.rs:85-127`, `hs/lanes.rs:484,655` | Slot and lane-owner liveness is `/proc/<pid>` existence. After a reboot, a reused pid can hold a Claude slot or lane forever. | Store pid plus `/proc/<pid>/stat` starttime (or the boot id). Treat a mismatch as dead. |
| G31 | minor | `hs/kjobs.rs:944-945` | A crash between a successful kernel push and writing `pending.jsonl` leaves the kernel untracked. | Write the pending row as `pushing` before the push. Reconcile looks up the deterministic slug on Kaggle. |
| G32 | minor | `hs/store.rs:8-59` | No fsync anywhere. A torn last JSONL line makes the **next** append join onto it, losing that row too. Several writers skip `write_atomic` (`hs/ops.rs:146,168`, `hs/kickoff.rs:1534`, `hs/objective.rs:699`, `hs/kjobs.rs:695-697`). | In `append_jsonl`, write `\n` first if the file doesn't end with one. Use `write_atomic` everywhere, with fsync on file and dir for `state.json`, `gates.jsonl` and `comp.json`. |
| G33 | minor | `hs/kickoff.rs:1859-1895` | On approval, `comp.approved=true` is written before directions, ideas and state, and the gate decision comes last. A crash in between starts the loop while the gate still shows open. | Write the gate decision and directions first, `approved` last (approval is already idempotent). |
| G34 | minor | `hs/socket.rs:117-157`, `hs/api/gates.rs:20-59` | 60 s undo windows live in memory, so a crash drops a pending 👍. This fails safe, but the user isn't told. | On restart, post "your approval of gX was lost in a restart; approve again". |
| G35 | minor | `hs/api/gates.rs:64`, `hs/api/more.rs:177,495`, `hs/digest.rs:69` | Views re-read the whole `events.jsonl`, which grows linearly over weeks. | Keep a byte-offset index or rotate `events.jsonl` monthly (`events-YYYYMM.jsonl`). |
| G36 | minor | `hs/slackout.rs:29-37`, `hs/wire.rs:29,89-91`, `hs/socket.rs:293-321` | The Slack outbox grows unbounded during quiet hours. Failed Slack sends are dropped. There's no read timeout on Socket Mode, so a half-open socket goes unnoticed until suspend or network detection. | Cap the outbox and fold it into one summary. Retry sends 3× with backoff. Add a 2× ping-interval read timeout that forces a reconnect. |
| G37 | minor | `hs/model.rs` (155 `serde(default)`, no `serde(other)`) | No schema version. Unknown enum values after a downgrade silently drop JSONL rows and make `state.json` fail to load. | Add `schema: u32` to `state.json` and `comp.json`, `#[serde(other)] Unknown` to enums, and refuse to start (exit 78) on a newer schema. |
| G38 | minor | gates (`hs/ops.rs:232-298`) | Open submit, CV, audit and kickoff gates never expire and are never re-pinged. | Re-ping open gates once a day in the digest. On the competition page, show the age of the oldest open gate. |
| G39 | minor | `hs/corpus.rs:16-19`, `hs/research/read.rs:317`, `docs/research-lane.md` | Public-gap mode is dormant (the CLI has no public scores). The paper reader is arXiv-only. Semantic Scholar without a key returns 429. | Known limitations: suggest the Semantic Scholar key in the setup wizard (`secrets.set semantic_scholar` already exists). |

### 1d. App: error paths and missing UI

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G40 | minor | `app/backend.rs:396-405`, `app/model.rs:551-552`, `app/data.rs:457-460` | Background fetch errors and unparsable replies are dropped. A pane read that failed during a disconnect is never retried (`want_once` skips keys in error). | Show a stale badge on views whose last refresh failed. Clear error keys on reconnect. |
| G41 | minor | `app/backend.rs:385-394` | The events subscription retries every 1 s with no backoff, and events in the gap are lost until the next full re-read. | Back off from 1 s to 10 s. Resubscribe with `since_seq` (the service replays) and force a re-read if the replay window was missed. |
| G42 | minor | `app/service.rs:153-158` | "Drain and stop" ignores a drain error and blocks up to 700 s behind a "…" toast. A service run by hand outside systemd can't be stopped from the app. | Make drain a long op with progress and a cancel. Show "drain failed, stop anyway?". |
| G43 | minor | `app/data.rs:649-691` | Pane caches (ledger, compute, records) aren't invalidated when the service restarts. | Invalidate on a new `hello.pid`, as screen data already does (`app/screens/mod.rs:431-437`). |
| G44 | minor | `hs/ctl.rs:378` | `version_handshake_and_events` is flaky under a full parallel test run (2 s timeout). | Raise to 10 s, or subscribe before the handshake asserts. |
| G45 | minor | app (no callers) | No UI for `comp.notes.*` (v1.1), `objective.run/finish/ingest_collect/mirror`, `comp.rescan`, `service.hold` (hold a running service), `doctor.run`, CV-change proposal (`hk mech cv`), or a manual package job (`hk mech package`). Final picks can only be approved or rejected, not edited. | Needed for the workflow: final-pick editing (pick 2 from the ledger) and `service.hold`. The rest can stay CLI-only for v1. |
| G46 | minor | `app/ui/screens.rs:1-3,70` | Stale comments say the screens are "built in later milestones". | Delete them. |

### 1e. Slack

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G47 | minor (decision) | `hs/api/mod.rs:177-186`, `hs/slackout.rs` | There is no "away" detection. Every post goes to Slack; app focus only silences desktop popups. The workflow says "Slack pings when away". | Optionally hold Slack *posts* (never pings) while the app has had focus within the last N minutes. This is a user decision (D5). |
| G48 | minor | `hs/kickoff.rs:1578-1583` | Neither a not-entered kickoff nor pending interview questions reach Slack (serve-kickoff.md lists Slack answers as P1). | Post one Slack message "kickoff X waiting for you in the app" when a kickoff waits for more than 10 min. |
| G49 | minor (docs) | `docs/architecture.md:35`, `docs/m1-s3.md` status, gq gate `g003` text | The docs say ✅/❌ approve gates; the code accepts only 👍/👎 (`hs/notify.rs:155-156,890`). m1-s3.md still says "Slack not yet run for real", but slack.md shows it working. | Fix the docs and the gq gate text. |

### 1f. Test infrastructure

| ID | Sev | Where | Gap | Fix |
|---|---|---|---|---|
| G50 | major | `app/service.rs:11` (`UNIT` const), `hs/paths.rs:19-23`, `hs/service.rs:54-90` | There's no way to run a **second, isolated service** under systemd: the unit name is fixed, and the socket dir comes from `XDG_RUNTIME_DIR` (which `systemd-run --user` also needs). The real E2E would therefore share `hk.service` and the real `HK_HOME` with titanic and gq. | (1) `HK_RUNTIME_DIR` override in `paths::runtime_dir`. (2) `hk service install --unit hk-e2e --home DIR` writes `hk-e2e.service` with `Environment=HK_HOME=DIR HK_RUNTIME_DIR=… HK_KAGGLE_BIN=… HK_NO_SUBMIT=1`, still with no `[Install]`. (3) The app reads `HK_UNIT` (default `hk.service`) and `socket_path` from `app.toml`, which already keeps systemctl control (`app/main.rs:101-102`). About 40 lines. |
| G51 | major | `app/main.rs:6-28` | No scripted mode for driving **writes**. iced exposes no accessibility tree (AccessKit is v1.1), so xdotool clicks are coordinate-bound and break on every restyle. | `--script FILE` hook, designed in §3.4. |

**Counts: 3 blockers (G01–G03), 19 major, 29 minor (51 total).** The grep markers turned up no real `todo!`/`unimplemented!`. The only real hits are G39 (`corpus.rs:16`, `read.rs:317`) and design limits (`objstep.rs:241`). The other hits are prose, test comments (`server.rs:1873,1944,2162`) or UI placeholder text.

## 2. Unverified list (exists, never exercised for real)

| # | What | Source | How to verify safely (no money, no public Kaggle action without approval, gq untouched) |
|---|---|---|---|
| U1 | `hk serve` under systemd: Type=notify, watchdog, Restart= stepping, StartLimit, OnFailure alert, ExecStopPost scope cleanup | journal is empty; all live runs were `hk run`/`hk step` | E2E S4, S16 and S17 on the isolated `hk-e2e.service`: `systemctl --user show hk-e2e -p NRestarts,Result`; `kill -9` the main pid; then `kill -STOP` it past 120 s for the watchdog. |
| U2 | The kickoff interview and plan draft (Opus `--json-schema`), NeedsEntry, approval through the held gate | no `kickoff/` dir anywhere | E2E S6–S9 on spaceship-titanic in the test home. |
| U3 | Lane dispatch (`lanes.rs`) in a real workspace with 3 slots | no lane events in titanic; only the ignored test `live_titanic_lanes_gpu_package` | E2E S10 with CPU-only limits (GPU budget 0) and `HK_NO_SUBMIT=1`. |
| U4 | Every app write path against the real service | all scripts use the read-only mock | E2E through the `--script` hook (§3.4). |
| U5 | GitHub push | `docs/m1-s3.md:191` (gq shows one `git_push` event, so linking worked once) | After G20: a local bare `file://` remote. Otherwise a new **private** throwaway repo (needs approval to create). |
| U6 | Slack round trip with buttons and 👍/👎, the undo window, `/hk` commands | m1-s3 says unrun; slack.md and the gq `g006` ping gate show one ping | S19 with the user present (≈2 min of their time). |
| U7 | Kaggle session caps, T4×2 billing, hidden reruns and quota, script-kernel code-comp submission | `docs/mechanics.md:169-176`, `docs/architecture.md:588` | Don't test on titanic. Measure on the first real code competition with an approved 1-GPU-hour budget. `hk mech sessions` reads caps without pushing. |
| U8 | Sleep and resume, offline detection, the auth-expiry pause and resume | design only | Sleep: `systemctl suspend` on the test unit while the user is away (needs approval: it suspends the laptop). Auth expiry: point the test unit's `HK_KAGGLE_BIN` at a wrapper that returns 401 for 20 min, then expect `auth_paused` → `auth_resumed`. |
| U9 | Usage pacing with real readings over a week; the T-phases, final picks and T-24h default | m1-s3 shows one `governor_pause` | Pacing: `usage.set` the share below the current reading (instant wait), then restore. Phases: `comp.settings.set final_deadline=now+73h` on the test competition, with submit disabled (G10). |
| U10 | Limits watchdog: live profile switch, GPU kill, disk-cap kill | unit tests only | S14: a 1-minute window with `cpus=1`, then `systemctl --user show hk-*.scope -p CPUQuotaPerSecUSec,MemoryMax`. Disk cap: `work_disk_gb=0.01` with an experimenter idea that writes 50 MB. |
| U11 | Code-competition package job and exact-objective mode in a live loop (beyond the gq history) | quantum docs | Not on gq. Run a package rehearsal with `HK_NO_SUBMIT=1` on a test copy, which the ignored live test already does (`HK_LIVE=1`, lanes.rs:1088). Run it once with approval. |
| U12 | Upgrade with drain (`hk service upgrade`) while a step is running | design | S16b on the test unit. |
| U13 | The 14 ignored live tests (`kjobs_real_*`, `real_jail_*`, `real_research_tools`, `corpus_real_*`, `kaggle_read_real_*`, `live_titanic_lanes_gpu_package`, `write_quantum_sample_kernels`) | `#[ignore]` | Run them by name, one at a time. Skip `kjobs_real_submissions_and_leaderboard` if it submits (check first). Skip `live_titanic_lanes_gpu_package` unless 0.5 GPU h is approved. |

## 3. End-to-end test plan

### 3.1 Preconditions (do these first)

1. **User decisions D1–D6** (§5) are made.
2. **Safety fixes landed:** G01 (or at least auto LB probes off for the test competition), G05, G06, G10, G20, G50, G51. Without G50 the test must share the real `hk.service`, and titanic would start. Without G10 and the wrapper below, a bug can submit.
3. Pause titanic in the **real** home with `hk comp pause titanic`, so that an accidental start of the real unit is harmless.
4. Never touch `~/.local/share/kaggle-harness/comps/gq`. Record its `sha256sum` and `state.json` at the start and compare at every phase gate. **A mismatch fails the test.**

### 3.2 Isolated environment (operator, shell)

```
E=$HOME/.local/share/kaggle-harness-e2e     # HK_HOME for the test unit
R=$XDG_RUNTIME_DIR/hk-e2e                   # HK_RUNTIME_DIR (ctl.sock lives here)
A=$(mktemp -d)                              # XDG_CONFIG_HOME / XDG_STATE_HOME for the app
```
- `$E/bin/kaggle` is a wrapper. It `exec`s the real kaggle, but exits 3 with "E2E: submit blocked" on `competitions submit`, unless `$E/allow-submit` exists and holds the one gate id the user approved. The unit uses it via `HK_KAGGLE_BIN`.
- `$E/remote.git`: `git init --bare` (needs G20).
- Slack: copy nothing until D4. Then copy `slack.json` (mode 600) into `$E`.
- Build: `cargo build --release -p harnessd -p hk-app`. `hk service install --unit hk-e2e --home $E` (G50).
- Display: `Xvfb :97 -screen 0 1920x1080x24 -nolisten tcp &`, with `DISPLAY=:97` and `VK_DRIVER_FILES=…/lvp_icd.json`, as `screens_smoke.sh` does. The app runs with `HK_UNIT=hk-e2e.service XDG_CONFIG_HOME=$A/cfg XDG_STATE_HOME=$A/state` and `app.toml` `socket_path="$R/ctl.sock"`. Nothing touches `:0` or the user's mouse.
- RPC probe: a 15-line `python3 -I` client that writes one JSON-RPC line to `$R/ctl.sock` and prints the reply. It is used only for **checks**; all actions go through the app (`--script`). It is the "JSON-RPC client path" fallback where §3.4 says so.

### 3.3 Ordered script

Cost columns: Claude = subscription usage, with API-equivalent figures from the measured runs in token-efficiency.md and research-lane.md. GPU = Kaggle GPU hours.

| Step | Operator drives (app `--script` unless noted) | Pass check | Claude | GPU | Approval |
|---|---|---|---|---|---|
| S0 | `cargo test --workspace` (re-run flaky G44 alone) | all green | 0 | 0 | — |
| S1 | Launch the app on :97; the wizard runs its checks | `--state-out`: Claude, Kaggle, bwrap Ok; gh Ok/Warn; screenshot | ~0 (`claude auth status`) | 0 | — |
| S2 | Wizard Install (`hk-e2e`) | `~/.config/systemd/user/hk-e2e.service` exists; `systemctl --user is-enabled hk-e2e` = `static`; no file in `*.wants/` | 0 | 0 | — |
| S3 | Pill → Start paused | `hello.held=true`; `status` shows nothing dispatched; `systemctl --user list-units 'hk-*.scope'` empty; journal (or the G14 log) has lines | 0 | 0 | — |
| S4 | Pill → Release; Stop; Start | state transitions in `--state-out`; `NRestarts=0` | 0 | 0 | — |
| S5 | Kickoff: URL `https://www.kaggle.com/competitions/spaceship-titanic`; goals: "Dev test. CPU only, GPU 0 h. No external data. Automatic LB probes off. Stop after 30 experiments." | `kickoff.get` stage = NeedsEntry (the user hasn't joined; checked: `userHasEntered=False`); the app shows the "Open rules" card | ~0 | 0 | — |
| S6 | **User** joins spaceship-titanic on the website (one click, accepts its rules). The operator then clicks Recheck entry. | stage moves to onboarding; the facts card has evidence quotes; probe kernel `hk-spaceship-titanic-probe` is private (`kaggle kernels list --mine`) | Sonnet facts ≈ $0.05 | 0 (CPU probe ~1–2 min) | **user action** |
| S6b | Crash test mid-round: when the stage reaches Interview and a round is generating, `systemctl --user kill -s SIGKILL hk-e2e` (shell) | Today it fails (G26: stuck). After the fix: the round regenerates after the restart and the app shows it | +1 Opus round | 0 | — |
| S7 | Answer rounds: the script picks the recommended option, except autonomy = "probes off" and GPU = 0 h; "Enough, go" after round 2 | `kickoff/state.json`: ≤ 5 rounds, ≤ 4 questions each; `transcript.jsonl` has every answer; filtered questions are logged | Opus ×2–5 ≈ 15–25k in / 5–8k out | 0 | — |
| S8 | Approval: try to approve with a tick missing (expect refusal), then tick all and approve; undo within 60 s; approve again | first refusal is visible; undo restores the gate; after 60 s `comp.json approved=true`, `autonomy.auto_lb_probe=false`, the kickoff gate is approved, `directions.jsonl` is verbatim; the loop starts within 60 s (`daemon_start` event) | plan draft Opus ≈ $0.2 | 0 | — |
| S9 | Watch for 1 h | split kernel done; ≥ 1 experiment through worker → lint → smoke → full → score → audit (`ledger.jsonl`, `audits.jsonl`); every kernel private; `lanes` show ≤ 3 claude slots | ≈ $0.1 per experiment + auditor | 0 | — |
| S10 | Autonomous for N = 6 h (then 24 h in S21) | ≥ 15 experiments; ≥ 1 strategist `plan_diff` gate; ≥ 1 research run; no `WorkerFailed` caused by the harness; no events storm (≤ 1 `git_push_refused` per hour); hk RSS stable (±20%) | ≈ $2–4 per 6 h API-equivalent (3 slots); stays under the 5 h cap by design | 0 | — |
| S11a | Gates: a submit gate opens for a new champion (probes off). **Reject** it from the Inbox | gate rejected; wrapper log shows no submit call | 0 | 0 | — |
| S11b | Approve the next submit gate, then **Undo** within 60 s | undo restores it to open; no submit | 0 | 0 | — |
| S11c | Approve one submit gate and let it apply | `$E/allow-submit` holds that id; `submissions.jsonl` +1; `lb_score` event; Kaggle shows 1 submission | 0 | 0 | **user approval: 1 real submission on spaceship-titanic** |
| S11d | Plan diff: Veto one, Apply-now another | `plan.history` shows both decisions | 0 | 0 | — |
| S12 | Worker stop: Stop the running worker in the competition view | its `hk-*.scope` is gone in 15 s; the idea is requeued (`ideas.list`); no ledger row with status WorkerFailed | 0 | 0 | — |
| S13 | Pause the competition mid-kernel; wait 20 min; Resume | no `step_start` while paused; the pending kernel is still collected after resume; `state.json paused` toggles; **no** auto-resume (G04 regression: also write a fake `auth_paused.json` entry first and check it is cleared) | 0 | 0 | — |
| S14 | Compute: set the default profile to cpus 1 / mem 2 GB; add a window for the next 10 min with cpus 0.5; set an override; run Limits test | `systemctl --user show <scope> -p CPUQuotaPerSecUSec,MemoryMax` matches within 15 s; the window switch applies live; `limits.status` meters move | 0 | 0 | — |
| S15 | Usage: set the 7-day share to 0.05 | within one tick a `governor_pause` event and an app banner appear; set it back to 0.8 and the loop resumes. Plus G22: after S10, `last_rate` timestamps are fresh from lane workers | 0 | 0 | — |
| S16 | Drain and stop, then Start | drain completes or reports checkpoint-stopped steps; no `hk-*.scope` remains; after Start, `pending.jsonl` is reconciled and the app reconnects without a manual action | 0 | 0 | — |
| S16b | Upgrade while a step runs (rebuild with a trivial version bump) | the new `exe` is in `hello`; the drained step resumes or is requeued | 0 | 0 | — |
| S17 | Crash: `kill -9` the main pid (shell, test unit only) | systemd restarts in ~10 s (`NRestarts=1`); the in-flight worker is requeued; the app reconnects; ops are restored (G27 fix). Also start held and crash: it must come back held (G08 fix) | 0 | 0 | — |
| S18 | Git: link `file://$E/remote.git` from the Git pane; set `push_every_min=5` in `$E/comps/<slug>/git.json` (test home only); then make the remote diverge | commits only on `harness` under `hk/`; scanner refusals logged; a push every 5 min; after the diverge, **one** refusal notification and backoff (G21 fix) | 0 | 0 | none if local. A GitHub repo would need approval (D3) |
| S19 | Slack (after D4): Settings → Slack test; ping gate; the user reacts 👍 on a `ping` gate, then 👎 on a second one; `/hk status` | `slack_gates.jsonl` and gate decisions recorded with `via: slack`; the undo message appears; only the configured user is obeyed (a reaction from anyone else is ignored, if a second account exists) | 0 | 0 | **user approval + ~2 min of the user's time** |
| S20 | Endgame: `comp.settings.set final_deadline = now+73h` (RPC client, since there's no app UI until G15) | phase moves to endgame; a final-pick gate opens; reject it; nothing is submitted at T-24h (after the G02 fix; today it would auto-submit, which the wrapper blocks and logs) | strategist ≈ $0.2 | 0 | — |
| S21 | Soak 24–48 h unattended (laptop awake, user logged in) | `du -sh $E` growth ≤ the G25 target; `events.jsonl` size; RSS of `hk` and `hk-app` stable; no unit restarts; journal or log has no panics; gq hashes unchanged | ≈ $8–16 per 24 h API-equivalent; pacing should keep it inside the share | 0 | — |
| S22 | Teardown: Stop; `hk service uninstall --unit hk-e2e`; leave `$E` for inspection | no `hk-e2e*` units; the real `hk.service` was never started (`systemctl --user show hk -p ActiveEnterTimestamp` empty); gq and titanic hashes unchanged | 0 | 0 | — |

The whole run uses no GPU: the kickoff sets GPU to 0 h and the default limits profile sets `gpu=false`. Kaggle CPU kernels are free. Claude usage for S5–S21 is roughly the equivalent of $15–25 in API terms over 2 days. It must start after the 7-day reset (Wed 2 Dec 02:00 UTC) or after D2.

### 3.4 Test-only automation hook: needed

Without it, writes can only be driven by xdotool coordinates or by keyboard-only use of the palette. That is brittle with iced, because there's no accessibility tree. A palette-only xdotool run (`Ctrl+K`, type the action name, Enter) is a usable stopgap for about half the steps, but not for interview radio groups or approval ticks.

Minimal design (`crates/hk-app`, behind cargo feature `e2e`, so it isn't in the .deb):
- `--script FILE` reads JSON lines and feeds them **into `App::update` as ordinary `Msg`s**, so the real reducer, backend calls, confirmation dialogs and undo timers are exercised. Only hit-testing and rendering are skipped, and screenshots cover those.
- Step kinds:
  - `{"do": "<name>", ...args}`: a small `ScriptStep` enum mapped to existing `Msg` variants. For example: `service` {action}, `open` {route}, `kickoff_start` {url, goals}, `kickoff_answer` {picks: "recommended" | {qid: idx}}, `kickoff_go`, `kickoff_tick` {key|all}, `kickoff_approve`, `gate` {slug, id, approve|reject|undo}, `plan` {veto|apply}, `worker_stop` {run}, `pause`/`resume` {slug}, `limits_set` {...}, `window_upsert` {...}, `usage_set` {...}, `git_link` {remote}, `slack_test`, `confirm` (accepts the open dialog).
  - `{"wait": "<predicate>", "timeout_s": N}`: a predicate over the model, e.g. `service==running`, `kickoff.stage==Interview`, `gate.open.kind==submit`, `toast~=Saved`.
  - `{"shot": "name"}`: iced `window::screenshot` to `$HK_E2E_OUT/name.png`.
  - `{"dump": "name"}`: model snapshot JSON.
- `--state-out FILE`: after every processed message, atomically write a JSON summary: service state, connected, toasts and errors, comps, open gates, kickoff stage, ops. The operator's checks read it instead of the screen.
- Safety:
  - The hook refuses to run unless `HK_UNIT` is set and not `hk.service`, and the socket path is not the default `ctl.sock`. So it can never drive the user's real service.
  - It exits non-zero on the first failed wait, with the last state dump.
- Size: about 300 lines (the `ScriptStep` mapping plus predicates). Existing `--show`/`--open` show the pattern (`app/app.rs:601-644`).

## 4. Priority order (usable as early as possible)

1. **Before the service is started again, even for a test** (days 0–1): resolve D1/D2, then fix G01 (or switch probes off per competition), G02, G05, G06, G04, G10, G08. Run `hk comp pause titanic` in the real home. Reinstall the current build (G13 manual: `hk service install` from `target/release`).
2. **Test infrastructure** (day 1): G50 (isolated unit), G51 (`--script`), G20 (local remote), G14 (file log, so failures can be diagnosed), G44.
3. **First E2E pass, S0–S9** (kickoff through first experiments). Fix what breaks. Expect G26 and G27 to show up here, so fix them early.
4. **Multi-day stability fixes:** G21 (push storm), G22–G24 (pacing correctness), G23 (ideas burned at the limit), G25 (disk), G07 (overage), G09 (must-confirm via Slack), G15 (competition settings in the app).
5. **E2E S10–S20, then the S21 soak.** At this point the harness is usable for a real competition kickoff from the app (the user's rule: no real kickoff until here).
6. **Before the first code competition:** G03, then U7 and U11 with an approved small GPU budget.
7. **Polish and robustness** (any order): G28–G38, G40–G43, G45–G49, G11, G12, G16–G19, G39.

## 5. Decisions the user must make

| # | Decision | Options |
|---|---|---|
| D1 | Automatic LB probes (G01) | (a) off by default, opt-in per competition [recommended]; (b) keep them on within cap − reserve, which contradicts "submissions gated"; (c) remove them entirely. |
| D2 | Final picks if unanswered (G02) | (a) never auto-submit; ping hourly from T-48h [recommended]; (b) keep the T-24h default as an explicit opt-in. |
| D3 | Git target for the E2E | (a) local bare remote after G20 [recommended, no public action]; (b) a new private throwaway GitHub repo (approve creating it); (c) skip pushes. Also: should real-run pushes stay ungated hourly batches (current code: no approval, private-repo check only)? |
| D4 | Slack in the E2E | (a) use the existing workspace and bot with a test channel; the user spends ~2 min reacting [recommended]; (b) skip Slack. |
| D5 | "Slack when away" (G47) | (a) keep sending everything to Slack (current); (b) hold non-urgent posts while the app was focused in the last 15 min. |
| D6 | Usage budget and timing | Start the E2E after the 2 Dec 02:00 UTC weekly reset (the reading was 93%), or temporarily raise the share for the test. Confirm that the 80% figure means the account-wide seven-day share (as coded, including the user's own interactive use), not "80% of whatever the harness is allotted". |
| D7 | The S6 rules acceptance on spaceship-titanic and the one real submission in S11c | Approve or skip. Skipping S11c leaves the submit path covered only by the wrapper's blocked-call log. |
