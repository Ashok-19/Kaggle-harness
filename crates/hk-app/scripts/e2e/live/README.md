# Live end-to-end test

These scripts drive the app against a real, isolated test service (`hk-e2e`). They were used for the 2026-11-29 run; the results are in [docs/e2e-report.md](../../../../../docs/e2e-report.md).

## What stays isolated

- **The service:** `hk service install --instance e2e` writes `hk-e2e.service` with no `[Install]` section, a home at `~/.local/share/kaggle-harness-e2e` and a socket at `$XDG_RUNTIME_DIR/hk-e2e/`. Your real `hk.service`, its home and the `hk` binary link are not touched.
- **The app:** it runs on a private Xvfb display (`:97`) with its own config and state under `.run/`. Nothing goes to display `:0` or your mouse.
- **Submissions:**
  - The unit is installed with `HK_NO_SUBMIT=1`.
  - The run used a drop-in (`~/.config/systemd/user/hk-e2e.service.d/e2e.conf`) instead. It sets `HK_NO_SUBMIT=0`, which makes `$HK_HOME/no_submit` the switch: present means blocked.
  - The drop-in also sets `HK_KAGGLE_BIN` to `kaggle-wrapper.sh`. The wrapper logs every submit, refuses any competition but spaceship-titanic, and refuses after 3 submits in total.

## Running it

```bash
cargo build --release -p harnessd
cargo build --release -p hk-app --features e2e
target/release/hk service install --instance e2e
crates/hk-app/scripts/e2e/live/run.sh crates/hk-app/scripts/e2e/live/p1.hks
```

`run.sh SCRIPT.hks` runs one phase:
- It starts Xvfb if needed and captures screenshots by the app's window id.
- It prints the result, the last errors and the toasts.
- State dumps go to `.run/out/` and screenshots to `.run/shots/`.

`rpc.py METHOD '{json}'` talks to the e2e socket only. It is used for the few checks the script hook has no step for: limits, usage share, notify settings.

## Phases

| Script | Step |
|---|---|
| `p1.hks` | Setup wizard checks; start paused, release, stop, start |
| `p2a.hks` | Python setup; kickoff composer → onboarding → interview round 1 |
| `p2b.hks` | Answer round 1, with an external `kill -9` during the round |
| `p3.hks` | Approval: refused without ticks; tick all; held 60 s; undo; approve again; the loop starts |
| `p11ab.hks`, `p11c.hks` | Submit gates from `/submit`: reject; approve + undo; approve and apply. `p11c` makes one real submission: lift `no_submit` first |
| `s12.sh` | Wait for a running worker, then stop it from the worker strip |
| `p13.hks` | Pause for 5 min, then resume |
| `p15.hks` | Usage pacing banner (set the share with `rpc.py usage.set` first) |
| `p16.hks`, `prel.hks` | Drain and stop; start paused; release |
| `p16b.hks` | Upgrade from the service menu |
| `p19.hks`, `p19b.hks` | Slack test message, gates and test gates for a person to react to |

Hard crashes are run from a shell: `kill -9 $(systemctl --user show hk-e2e -p MainPID --value)`.

## Teardown

```bash
target/release/hk service uninstall --instance e2e
rm -rf ~/.config/systemd/user/hk-e2e.service.d
systemctl --user daemon-reload
```

The test home stays for inspection. Delete it by hand when you no longer need it.
