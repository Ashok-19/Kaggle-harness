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

Install the newer `.deb` the same way. Then run `hk service install` again so the per-user copy
of the binary matches (`hk stop` first if it is running).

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
