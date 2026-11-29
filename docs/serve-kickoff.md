# Always-on service (`hk serve`) and kickoff (`hk new`)

This design comes from an Opus review with web research (2026-11-28). The user decided:
- the service is P0 + P1 and **never auto-starts**;
- the interview runs at most 5 rounds × 4 multiple-choice questions;
- sleep is handled by the harness;
- testing is limited to smoke and simple runs, with no real competition kickoff until the desktop app is ready.

## A. `hk serve`: one supervisor

### What runs inside

**Competition loops**
- One tokio task per active competition (approved, not paused, not closed).
- Each task runs `daemon::run` and holds that competition's `daemon.lock`.
- If a loop panics, it is caught at the `JoinHandle` and restarted with backoff. The 3rd panic pings the user.

**Shared governors**
- A fair, FIFO in-process claude-slot semaphore. The file locks remain for dev tools.
- One shared `Kaggle` client with a session cap (GPU ≤ 2, CPU ≤ N), shared by all competitions. This is new.
- Usage pacing.

**Slack and timers**
- Slack: `slackrt::owner_loop` (Socket Mode when the `xapp` token exists, otherwise polling).
- Timers: one loop over all competitions for the digest, hourly push and corpus refresh. It replaces the per-competition `background(slug)`.

**Control socket** (`$XDG_RUNTIME_DIR/hk/ctl.sock`, mode 0600)
- Peers are checked with SO_PEERCRED. A caller whose cgroup is an `hk-*.scope` worker scope is refused.
- It speaks JSON-RPC: `comp.*`, `gate.*`, `idea.add`, `directions.*`, `kickoff.*`, `events.subscribe`, `drain`, `status`.
- The M2 app is just a client of this socket.

**Single instance and pickup**
- `locks/serve.lock` stops a second supervisor from running.
- New or approved competitions are picked up at once through the socket, plus a 60 s rescan of `comps/`.
- Logs are tracing-style lines tagged with the competition slug, written to journald.

### systemd user unit, never auto-started

`hk service install` writes `~/.config/systemd/user/hk.service` and `hk-alert.service`. **It doesn't enable either**, so they have no `[Install]` autostart:
- After a reboot nothing runs until the user types `hk start`.
- `hk stop` stops the service. `hk service status|logs [slug] [-f]|upgrade|uninstall`.

| Setting | Value |
|---|---|
| Start type | `Type=notify` with `READY=1`; `WatchdogSec=120s`, pinged only while the runtime's timer task is alive |
| Restart | `Restart=on-failure`, `RestartSec=10s`, `RestartSteps=5`, `RestartMaxDelaySec=15min` |
| Crash-loop limit | `StartLimitIntervalSec=1h`, `StartLimitBurst=8` |
| When it fails | `OnFailure=hk-alert.service` → `hk alert --supervisor-failed` (Slack ping via curl plus `notify-send`) |
| Exit 78 | configuration error: no restart loop, just an alert |
| Stop | `KillMode=mixed`, `TimeoutStopSec=90s`, `ExecStopPost=-systemctl --user stop 'hk-*.scope'` |
| Environment | absolute `PATH` resolved at install; `NOTIFY_SOCKET` and `WATCHDOG_*` cleared for children |

The `sd_notify` datagram is hand-rolled; no new crate is needed.

### Starting and stopping

**On start**
- Stop stale `hk-*.scope` units (orphan workers).
- Run `hk doctor`: claude version pin, bwrap, kaggle auth, gh, python 3.13 for exact-objective competitions.
- Resolve `hook_exe` once, to the versioned real path.

**On SIGTERM**
1. Stop dispatching.
2. Send SIGINT to running workers.
3. `wire::flush()`.
4. Release locks and exit 0.

### Upgrades

`hk service upgrade` (P1 adds the automatic drain):
1. Build, then install to `~/.local/lib/hk/hk-<ver>-<sha>`.
2. Atomically repoint the `~/.local/bin/hk` symlink.
3. `drain`: no new workers, 10 min grace, then checkpoint restart; Kaggle kernels are reconciled.
4. Restart the service.

The CLI and the supervisor shake hands on version. Three old builds are kept.

### Sleep and network

**Sleep.** A 5 s tick compares the monotonic clock with wall time. A gap over 60 s means the laptop slept. On resume the harness:
- reconnects Socket Mode now;
- runs a catch-up poll;
- reconciles Kaggle;
- re-reads usage;
- logs the suspended span, keeps it out of the idle metrics, and reports it in the digest.

**Network.** The harness retries in code, because user units can't wait on `network-online.target`.

**Battery (P1).** A limits profile keyed on `/sys/class/power_supply/AC*/online`.

### What alerts the user

- The unit failed or hit its start limit.
- A watchdog kill.
- Three panics in one loop.
- Claude or Kaggle auth expired. The affected competitions pause and the user is pinged; the service doesn't exit.
- A loop that hasn't ticked for over 2 h while the laptop wasn't asleep.
- Offline for more than 2 h: one summary when it comes back.
- A failed doctor check.

### Dev tools

`hk run <slug>` stays. If the supervisor holds that competition's lock, it says so. `hk slack serve` is removed.

## B. `hk new <competition URL|slug>`: kickoff

### What the user sees

1. They type `hk new <url>` and then their goals and directions (free text; a blank line ends it).
2. **Onboarding progress** (3–6 min). Each item is shown with its evidence:
   - entry status (`userHasEntered`). If not entered, the harness shows "open …/rules, Join and accept, press Enter"; it never accepts terms itself.
   - deadlines and submission limits
   - id and target columns, from the sample submission header
   - metric → direction, from a quote on the Evaluation page matched against the kit's metric registry
   - a probe kernel: rows, dtypes, time span, train/test time order → CV default
   - feasibility against Kaggle quota and local limits
   - the scorer type: holdout, or exact-objective when there is a built-in evaluator. LB-only and simulator scorers are "unsupported in M1" for now.
   - the public-code policy default
3. **Interview**: up to 5 rounds × 4 multiple-choice questions. Every question has a recommended option. Enter accepts all the recommendations; `g` means "enough, go".
4. **Approval screen**, with `y`, `n` or `e`. `e` opens `$EDITOR` on `kickoff.toml`. It shows:
   - each contract field tagged fact, inferred, your answer or default ("not asked");
   - the CV scheme;
   - plan v1;
   - directions D1…Dn, each with how it is enforced;
   - seed ideas.
5. `y` approves through the socket. The supervisor starts the loop. The first strategist run is skipped, because plan v1 exists.

### Who does what

**Code, deterministic.** Everything listed in step 2 that comes straight from the CLI or files: entry, deadlines, limits, file sizes and modality, sample-submission columns, the probe kernel (written by the harness, run before approval), task type from the target dtype, metric → direction, scorer type, feasibility table, public-code default, CV default.

**Sonnet**, no tools. It extracts the metric, code-competition, internet, external-data and timeline facts from page text (HTML stripped, ≤ 6k tokens per page). Every value must quote a substring of the page, or it falls back to "ask the user". CLI quirk: `kaggle competitions pages <comp> list <comp>`; only the trailing positional is honoured.

**Opus interviewer**, no tools, `--json-schema`. Each round is a fresh `claude -p` (Opus, medium) with:
- a cached system prompt;
- the facts card;
- the user's text;
- the Q/A transcript, which the harness keeps in `kickoff/transcript.jsonl`.

There is no `--resume`, so answers can arrive hours later. A missing `structured_output` gets one retry, then defaults.

**How the interviewer picks questions.** It drafts 2–3 candidate first bets. Each option of each question must map to the candidate or plan parameter it selects.

**Code filters the questions.** It drops:
- questions whose options all lead to the same plan;
- questions about something the facts already settled;
- compound questions;
- anything about the endgame.

**Coverage checklist, owned by code:**
- ambition;
- GPU budget;
- autonomy and risk;
- external data and pretrained models;
- public code;
- CV, but only if the probe flags time or group ambiguity;
- the user's hypotheses;
- hard no-gos.

The interview stops when every item is resolved, when the candidates converge, or at the caps. The budget is about 15–25k input and 5–8k output tokens.

**Always confirmed by the user** on the approval screen: metric and direction, CV scheme, the external-data and public-code policy, automatic LB probes and the submission reserve, GPU share, and the target, plus the daily submission cap when the page scan found none (the harness default). The confirmation is recorded with the confirmed values (`kickoff/confirmed.json`); every approval path checks it (the app, Slack 👍, `hk gate approve`, `kickoff.approve`). A kickoff gate whose must-confirm fields were never confirmed, or were edited since, can only be approved from the app's kickoff form or `hk new`, which show them; any other path is refused and the reason posted.

**Recovery.** At service start, a kickoff left in a working stage (onboarding, an interview round being generated, the draft) is resumed, and an approval a crash interrupted (gate decided, contract not yet approved) is finished. A kickoff waiting on you for more than 10 min (joining the competition, answers, approval, an error) posts one Slack ping per wait.

### What the kickoff produces

- **`comp.json` and `mission.md`**, the contract.
- **`plan.json` v1**, checked by code:
  - the bet is ≤ 120 words;
  - the kill criterion is a metric plus a threshold plus a date;
  - the review date is ≤ 7 days out;
  - the phase is Baseline or Explore only.
- **`directions.jsonl`**: the user's words, kept verbatim. The model only classifies each direction:

  | Class | What it becomes |
  |---|---|
  | constraint | compiled into enforced settings: `allowed_sources`, limits, autonomy, policy |
  | avoid | a user tombstone, refused at the server-side idea gate |
  | idea | a user idea in the reserved share |
  | preference | advisory text |

  At most 12 active directions and 600 tokens. They are injected into the cache-stable system suffix of the strategist, the fresh-eyes strategist and the auditor. Agents can never write them, and plan diffs can't touch them.
- **Seed ideas**, at most 5, through the normal idea gate.
- **One `kickoff` gate**, replacing the mission gate. In Slack the 60 s undo for 👍 applies to it.

**Auditor drift check (P1).** For each direction, the auditor reports honoured, violated or n/a, with an evidence id. A violation pings the user and opens a gate.

**Stale preferences (P1).** A preference with no linked idea or experiment after 7 days escalates.

**Editing directions.** Through `hk directions <slug> [add|retire|edit]`, `/hk directions`, and the app, all via the same socket method.

### App, Slack and hackathons

**App.** The flow is `kickoff.start / answer / approve` plus the push events `kickoff.progress / questions / draft`. Kickoff state survives restarts. In Slack (P1), interview questions can be answered with buttons.

**Hackathons (M2).** A brief onboarder replaces the Kaggle API:
- every contract field must be confirmed by the user;
- there is an extra round to settle the rubric, a proxy metric and the deliverables;
- the scorer is `judged`.

## Not built

- logind or D-Bus integration, inhibitor locks, inotify, socket activation;
- per-competition template units;
- an LLM supervisor;
- open-ended chat interviews;
- LLM rewrites of the user's words;
- `/hk new` in Slack;
- auto-update from git;
- autostart at login or boot.
