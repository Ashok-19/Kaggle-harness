A fix release: plan changes no longer pile up. Upgrade if you run 0.1.13 or earlier.

## Fixed

- **A new plan change replaces an older one still waiting.** It used to queue behind it: on gq, four were waiting at once.
- **A plan change applies after 1 hour** (was 6) unless you veto it in the app. Under a stall the strategist proposes one every 30–60 minutes, so a 6-hour window kept the plan in force about 6 hours behind.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.14_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.14_amd64.deb.sha256`.
