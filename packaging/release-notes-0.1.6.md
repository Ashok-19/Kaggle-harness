A fix release. Upgrade if you run 0.1.5 or earlier.

## Fixed

- **A failed idea no longer runs again and again.** A worker can fail in a debug round: it gives up, or its fix doesn't build. In that case the experiment was recorded but its idea stayed "running". The next pass took it for an experiment a restart had cut off and queued the same idea again, so it could keep spending worker sessions. Now:
  - the idea is closed with the experiment's outcome;
  - only a worker cut off by a shutdown or an upgrade is requeued;
  - a stop you asked for keeps its own rule (requeue or drop).

## Install

```bash
sudo apt install ./kaggle-harness_0.1.6_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.6_amd64.deb.sha256`.
