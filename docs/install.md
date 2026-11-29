# Installing the Kaggle harness

One `.deb` ships both programs at the same version: `hk` (the supervisor and CLI) and `hk-app`
(the desktop app). Nothing starts on its own: there is no autostart entry, no tray icon, and
the systemd user units are never enabled.

## Build the package

```sh
packaging/build-deb.sh              # cargo build --release, then package
NO_BUILD=1 packaging/build-deb.sh   # package what is already in target/release
```

The package lands in `target/debian/kaggle-harness_<version>_amd64.deb`. Check what is in it:

```sh
dpkg-deb -c target/debian/kaggle-harness_*.deb
lintian target/debian/kaggle-harness_*.deb
```

## Install

```sh
sudo apt install ./target/debian/kaggle-harness_0.1.0_amd64.deb
systemctl --user daemon-reload      # lets a running user manager see the unit templates
```

| Path | What |
|---|---|
| `/usr/bin/hk`, `/usr/bin/hk-app` | the two programs |
| `/usr/share/applications/kaggle-harness.desktop` | "Kaggle Harness" in the app menu |
| `/usr/share/icons/hicolor/*/apps/kaggle-harness.{png,svg}` | the icon |
| `/usr/lib/systemd/user/hk.service`, `hk-alert.service` | unit templates: no `[Install]` section, so they cannot be enabled |
| `/usr/share/doc/kaggle-harness/` | this file, copyright, changelog |

The package has no maintainer scripts. It does not start, enable or restart anything.

## First run

1. Run `hk service install` once. It copies the binary to `~/.local/lib/hk/`, points
   `~/.local/bin/hk` at it and writes `hk.service` and `hk-alert.service` to
   `~/.config/systemd/user/`. Those copies take precedence over the packaged templates, and
   `hk start` uses them. They are never enabled either.
2. Open **Kaggle Harness** from the app menu (or run `hk-app`). The setup wizard checks Claude,
   Kaggle, gh, bwrap and Python, then Slack.
3. Start the service from the app's service pill, or with `hk start`. It runs until `hk stop`
   and does not come back after a reboot until you start it again.

To try the app without the service, point it at the mock server:

```sh
hk mock-serve --fixture fixtures/titanic --loop &
hk-app --socket "$XDG_RUNTIME_DIR/hk/mock.sock"
```

## Upgrade

The supported path is the `.deb`: install the newer one the same way, then run
`hk service install` again so the per-user copy of the binary matches (`hk stop` first if it is
running). From a source tree, `hk service upgrade` builds **both** `hk` and `hk-app`, installs
them under `~/.local/lib/hk/` (links `~/.local/bin/hk` and `~/.local/bin/hk-app`), drains the
running service (10 min grace) and restarts it. Restart the app afterwards.

Every build carries a build id (git sha, `-dirty` for uncommitted changes, and the UTC build
time): `hk service build-id` prints it and the service reports it in `hello.build`, so a stale
service is visible even when the protocol version did not change.

## Staying up for days

- The service is a **user** unit: logging out stops your user manager and with it `hk`. Stay
  logged in (a locked screen is fine). `loginctl enable-linger` would keep it running after
  logout, but that is your choice; the harness never sets it.
- The service writes its own log, rotated by size (10 MB × 5), at
  `~/.local/share/kaggle-harness/logs/hk.log` (`hk service log-file`, or `logs.tail` from the
  app). On machines whose user journal is volatile ("No journal files were found"), set
  `Storage=persistent` in `/etc/systemd/journald.conf` if you also want `journalctl` history
  across reboots.
- Disk use is bounded by retention (worker transcripts gzipped after 7 days and deleted after
  60, except the champion's and banked runs; kernel build dirs deleted after 3 days; event logs
  rotated monthly; the harness workers' own Claude session files under `~/.claude/projects`
  cleaned the same way — never your own sessions). Override in
  `~/.local/share/kaggle-harness/retention.json`.

## Safety switches

- `HK_NO_SUBMIT=1` in the service environment, or a file `~/.local/share/kaggle-harness/no_submit`,
  refuses every submission (LB probes, user-approved submits, finals, code packages). A refusal
  is recorded as `submit_refused`, never as a failure.
- Extra usage: if a Claude call reports overage billing, all dispatch stops at once and you get
  a ping. Turn extra usage off in your Claude account, then `hk usage clear-overage` (or
  `usage.set {clear_overage: true}`).
- "Start paused" in the app (`hk serve --hold`, `service.hold`) writes
  `~/.local/share/kaggle-harness/hold`, so a crash restart comes back held; releasing removes it.

## A second, isolated service (tests)

`--instance NAME` (or `HK_INSTANCE=NAME`) gives everything its own name:

| | default | `--instance e2e` |
|---|---|---|
| unit | `hk.service`, `hk-alert.service` | `hk-e2e.service`, `hk-e2e-alert.service` |
| harness home | `~/.local/share/kaggle-harness` | `~/.local/share/kaggle-harness-e2e` |
| socket | `$XDG_RUNTIME_DIR/hk/ctl.sock` | `$XDG_RUNTIME_DIR/hk-e2e/ctl.sock` |
| worker scopes | `hk-*.scope` | `hkx-e2e-*.scope` |

`hk --instance e2e service install` writes that unit (still no `[Install]` section) with
`HK_NO_SUBMIT=1` (set `HK_NO_SUBMIT=0` in the installing shell to allow submissions) and the
installing shell's `HK_KAGGLE_BIN`, if any. `HK_HOME` and `HK_RUNTIME_DIR` still override the
paths. Start and stop it with `hk --instance e2e start|stop`; point the app at it with
`hk-app --instance e2e --socket "$XDG_RUNTIME_DIR/hk-e2e/ctl.sock"`. The two services never
share a socket, a home, a lock or a worker scope.

## Uninstall

```sh
hk stop                       # if it is running
hk service uninstall          # removes the per-user units (the copied binaries stay)
sudo apt remove kaggle-harness
systemctl --user daemon-reload
```

`apt remove` leaves your data alone. Remove it by hand if you want it gone:

- `~/.local/lib/hk/` and the `~/.local/bin/hk` symlink (binaries copied by `hk service install`)
- `~/.config/hk/` (app settings, keymap, themes)
- `~/.local/state/hk/` (window layout and drafts)
- the harness home with the competitions (`$HK_HOME`, see `hk doctor`)
