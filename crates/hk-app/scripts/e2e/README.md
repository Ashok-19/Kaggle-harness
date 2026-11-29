# The e2e automation hook

A test-only way to drive hk-app's write paths without coordinates (G51,
docs/readiness-audit.md §3.4). It lives in `crates/hk-app/src/e2e.rs` behind the cargo
feature `e2e`. The release binary and the .deb are built without it, and there `--script`
is an error.

```sh
cargo build -p hk-app --features e2e
target/debug/hk-app --instance e2e --script my.hks --state-out /tmp/e2e/state.json
target/debug/hk-app --socket $XDG_RUNTIME_DIR/hk-e2e-smoke/mock.sock --script my.hks
crates/hk-app/scripts/e2e/smoke.sh        # against `hk mock-serve`, on a private Xvfb
```

Each step becomes the `Msg`s that its button, field or key would send, and goes through
`App::update`. So the real reducer, backend calls, confirmation dialogs, undo toasts and op
tracking all run. Only hit-testing and drawing are skipped; `shot` covers those.

After every step, `--state-out` is rewritten atomically with a JSON snapshot. The run stops at
the first failed `wait` or `assert`:
- the exit code is 1;
- `result` in the snapshot says why (`failed: line N: …`);
- every script line is checked before anything runs, so a typo fails at once with exit 2.

## Safety: the refusal rule

The hook never drives the user's real service. It refuses (exit 2) unless one of these holds:
- **An instance is given.** Use `--instance NAME` or `HK_INSTANCE=NAME`, with the service's G50
  naming:
  - unit `hk-NAME.service`;
  - socket `$XDG_RUNTIME_DIR/hk-NAME/ctl.sock` (or `$HK_RUNTIME_DIR/ctl.sock`);
  - binary `~/.local/bin/hk-NAME`;
  - app files `~/.config/hk-NAME` and `~/.local/state/hk-NAME`.
- **An explicit `--socket` has a path component containing `e2e`.** Service control is off for a
  custom socket.

The default instance's socket (`$XDG_RUNTIME_DIR/hk/ctl.sock`) is refused in every case.

## Script format

- One step per line.
- `#` starts a comment.
- Words are separated by spaces; `"double quotes"` keep spaces.
- Inside quotes, `\"`, `\\` and `\n` are escapes.

### Navigation

| Step | What it sends |
|---|---|
| `nav ROUTE` | `Msg::Nav`. ROUTE is one of `overview`, `inbox`, `ideas`, `compute`, `settings`, `setup`, `kickoff`, `comp:SLUG`. |
| `select SLUG` | Opens a competition, like a sidebar row. It fails if SLUG is unknown. |
| `pane PANE` / `pane close` | Toggles the right pane open on `ledger`, `ideas`, `plan`, `jobs`, `gates`, `compute`, `objective` or `records`. |
| `tab NAME` | On the Settings screen, a settings page. On Ideas, `board`, `directions`, `research` or `tombstones`. Otherwise a records tab, matched by label prefix: `digest`, `event`, `facts`, `audits`, `git`, `sources`, `cv`, `settings`. |
| `action ID` | `Msg::Act`: a keymap action such as `nav.inbox`, `pause.all`, `undo` or `transcript.find` (see `keymap::ACTIONS`). |
| `key COMBO` | A key press, as `Msg::Key`, for example `key ctrl+k`, `key enter` or `key escape`. |

### `type FIELD TEXT`

`type` sets a field to TEXT. The text-editor fields (goals, notes) are replaced.

| Fields | Target |
|---|---|
| `kickoff.url`, `kickoff.slug`, `kickoff.goals` | The kickoff composer. |
| `kickoff.note:QID`, `kickoff.own:QID` | A note, or your own answer, for interview question QID. |
| `kickoff.field:KEY` | A field on the approval form. |
| `composer` | The competition composer. |
| `ask` | The Actions-menu question. |
| `idea.new` | The new-idea text. |
| `palette`, `settings.search`, `rename`, `events` | The palette query, the settings search, the rename box, and the event-log filter. |
| `settings:KEY` | The competition settings editor. KEY is one of `daily_submission_cap`, `submission_reserve`, `auto_lb_probe` (`true` or `false`), `public_code_policy`, `workspace_cap_gb`, `deadline`, `final_deadline`, `entry_deadline`, `merger_deadline`, `target`, `out_of_scope`, or `ROLE.model`, `ROLE.effort` or `ROLE.max_turns`, where ROLE is `experimenter`, `strategist` or `auditor`. |
| `notes` | The competition notes. The Settings tab must be loaded first. |
| `slack.bot`, `slack.app`, `slack.channel`, `slack.user`, `slack.team`, `slack.app_id`, `slack.digest` | The Slack step of the setup wizard. |
| `git:SLUG` | The GitHub remote for SLUG. |

### `press NAME [ARGS]`

`press` presses a named button or action. Where an argument is a SLUG, it defaults to the
competition on screen.

| Names | What they do |
|---|---|
| `kickoff.start`, `kickoff.send`, `kickoff.accept`, `kickoff.go` | `send` sends the answers as they are, `accept` accepts all, and `go` means enough questions, go to the draft. They act on the selected kickoff. |
| `kickoff.pick QID KEY`, `kickoff.tick KEY`, `kickoff.tickall`, `kickoff.save`, `kickoff.approve`, `kickoff.reject` | The interview and approval-form controls. |
| `kickoff.select SLUG` / `kickoff.select new` | Selects a kickoff, or the new-competition composer. |
| `composer.send`, `idea.add` | Send the composer; add the typed idea. |
| `confirm`, `cancel` | Accept or cancel the open confirmation dialog. These two also work without `press`. |
| `palette`, `palette.submit`, `palette.close` | Open the palette, pick the current result, close it. |
| `service ACTION` | ACTION is `install`, `start`, `start-paused`, `stop`, `drain`, `restart` or `upgrade`. |
| `release`, `hold`, `rescan`, `doctor`, `logs`, `report.close` | `doctor` runs `doctor.run`; its result opens in a report dialog. |
| `drain.stop`, `drain.dismiss` | **Stop now** on a drain, and closing the drain panel after a failure. |
| `pause [SLUG]`, `resume [SLUG]`, `pause.all` | Pause or resume a competition, or pause them all. |
| `settings.open [SLUG]`, `settings.save`, `settings.reset`, `notes.save` | The competition settings editor and the notes. |
| `slack.save bot\|app\|cfg\|ids\|digest`, `slack.test`, `slack.ping` | The Slack step: save one group of fields, send a test, ping a gate. |
| `git.link [SLUG]` | Link the competition to the typed GitHub remote. |
| `op.cancel ID\|all` | Cancel one long op, or every running one. |
| `worker.stop RUN [SLUG]` | The worker strip's **Stop…** on run RUN (for example `e0012/r0`, or a role run id). The service asks to confirm first; follow with `confirm`. |
| `undo`, `toast.close` | Undo the latest undoable toast; close every toast. |
| `retry` | Retry every failed background read and pane read. |
| `reconnect`, `escape`, `recheck`, `limits.test`, `py.setup`, `setup.done` | — |
| `menu service\|actions\|slash\|comp:SLUG\|none` | Open a menu, or close it. |

### Gates, time and output

| Step | What it does |
|---|---|
| `gate approve\|reject [SLUG [ID]]` | Decides the first open gate that matches, as the inbox does. It sends `plan.apply`/`plan.veto` for a plan change. A kickoff gate opens the approval form instead. |
| `gate undo` | Undoes the last decision. |
| `tick [N]` | Sends N clock ticks (toast timers, countdowns). |
| `wait PRED [timeout=S]` | Waits until PRED holds. The default timeout is 10 s. |
| `assert PRED` | PRED must hold now. |
| `sleep 500ms` / `sleep 2s` | Waits for the given time. |
| `shot NAME` | Takes a screenshot. By default it is iced's own, saved as `$HK_E2E_OUT/NAME.ppm` (next to the state file without `HK_E2E_OUT`); it can miss text drawn in the same frame. With `HK_E2E_SHOT=external`, the step writes `NAME.shot-request` and waits up to 20 s for the driver to capture the real window and delete the file. `smoke.sh` does that with xwd and saves the PNG. |
| `dump NAME` | Writes the snapshot to `$HK_E2E_OUT/NAME.json`. |
| `log TEXT`, `exit` | Echo TEXT to stderr; stop here and pass. |

### Predicates

A predicate is `PATH OP VALUE`, or the compact form `PATH==VALUE`. PATH is a dot path into the
snapshot, for example `comps.titanic.activity`, `toasts.0` or `toasts.len`.

| OP | Holds when |
|---|---|
| `==`, `!=` | The text is or is not equal. `null` matches a missing value. |
| `~=`, `!~` | Some element contains the value, or none does. For a list, every element is checked. |
| `>=`, `<=`, `>`, `<` | The numeric comparison holds. |
| `changed` | The value differs from what it was when the wait began. Use it for "a store key changes". |
| `exists`, `missing` | The value is present and not null, or it is not. |

## The snapshot (`--state-out`, `dump`)

| Key | Contents |
|---|---|
| `route`, `selection`, `pane`, `tab`, `settings_page`, `menu`, `palette` | Where the app is. |
| `connection` | `connecting`, `connected` or `down`. |
| `service` | `{state, held, mock, detail, pid, version, custom_socket, can_write, can_dispatch}`. |
| `unit`, `instance` | What the service buttons control. |
| `toasts`, `toast_tones`, `errors`, `last_error` | The toasts on screen, their tones, the error toasts, and the newest error. |
| `confirm`, `confirm_method` | The open confirmation's summary and method. |
| `report`, `logs` | The open report dialog and logs dialog. |
| `drain` | `{error, stopping}` while a drain runs. |
| `gates`, `gates_open` | `[{slug, id, kind, status, pending}]`, and the number open. |
| `kickoff`, `kickoffs` | `kickoff` is `{sel, stage, round, running, waiting_on_user, busy}`; `kickoffs` maps slug → stage. |
| `comps` | slug → `{activity, phase, running, open_gates, paused, approved, kickoff_stage}`. |
| `ops`, `ops_running` | The long ops, and how many run. |
| `seq`, `events`, `resyncs`, `stamps` | The event stream, with `stamps` keyed by `topic\|slug`. |
| `data` | Each pane or screen read, for example `CompSettings:titanic`, `Notes:titanic` or `Kickoff:s5`. The value is `ready`, `loading`, `stale` or `error: …`. |
| `fetch_errors` | Background reads whose last try failed. |
| `settings_edit` | The unsaved settings-editor fields. |
| `composer` | The composer draft. |
| `step`, `steps`, `line`, `last_step`, `result` | Progress. `result` is `running`, `passed` or `failed: …`. |

## Example

```
wait connection == connected timeout=30
select titanic
press settings.open
wait data.CompSettings:titanic == ready
type settings:auto_lb_probe true
press settings.save
wait confirm ~= "probes a day without asking"
confirm
wait errors ~= "read-only"          # the mock refuses every write
```

`smoke.hks` is the full smoke script. Against a real test instance
(`hk --instance e2e service install`), the same steps run and the writes go through.
