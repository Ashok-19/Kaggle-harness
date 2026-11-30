A fix for 0.1.17's discussion watcher. Upgrade if you run 0.1.17.

## Fixed

- **The discussion digester starts now.** In 0.1.17 its sandbox had no access to the Claude CLI, so every digest failed at start with "scope … did not appear". Polling and pinned-topic pings were not affected.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.18_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.18_amd64.deb.sha256`.
