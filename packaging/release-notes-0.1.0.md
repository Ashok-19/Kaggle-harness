First release of Kaggle Harness: an autonomous Kaggle competition harness, plus a native desktop app to run it.

## What's in the package

- **`hk`**, the service. It supervises Claude workers (your Claude subscription, no API key) in a bubblewrap sandbox under systemd user scopes with cgroup limits, and runs experiments on Kaggle kernels through the Kaggle CLI.
- **`hk-app`**, the desktop app (native Rust, iced). You open it, give a competition and your goals, answer the multiple-choice interview, and approve the plan; the harness then runs on its own. Gates, plan changes, ideas, the ledger, compute limits and settings all live in the app.
- **A desktop entry and icon.**
- **systemd user unit templates.** These are never enabled: nothing starts at login or boot.

## Highlights

- **Kickoff:** evidence-backed onboarding, a short interview of up to 5 rounds of 4 questions, and an approval form. Your directions are kept verbatim and enforced as settings.
- **Validation:** a holdout with a bootstrap acceptance test, a spot re-score of every run, an auditor, and gates with a 60 s undo.
- **Submissions:**
  - automatic LB probes within a daily budget and an optional per-day limit;
  - a late-window reserve that opens slots before Kaggle's daily reset;
  - finals are never submitted without your approval.
- **Anti-local-optimum rules:** public code is ideas only, plus prediction twins, family quotas, a fresh-eyes strategist and ablation-first.
- **Research lane:** papers, released code and past writeups, with verified quotes and a measured hit rate.
- **Competition mechanics:** a GPU ledger with weekly pacing, time and group CV schemes, a code-competition package job with rehearsal, and two lanes per competition.
- **Your machine stays yours:**
  - One total limit for the whole harness (a systemd slice), with time windows and a battery profile.
  - Local work is light by construction:
    - verification, extraction and training always run in Kaggle kernels;
    - local helpers get 1 core and a hard time and CPU budget;
    - worker shell commands time out.
  - Downloads are capped: 100 MB per artifact and 200 MB for a data mirror. The harness keeps max(10 GB, 10 %) of the disk free and its own home under 5 GB.
  - Adaptive compute: the harness watches your own memory and CPU pressure. When you start heavy work, it throttles, holds new workers and, if it must, checkpoints and requeues one. It stays off the GPU while you use it. The app shows "Throttled: you're busy".
  - Usage pacing on your Claude weekly share stops on any extra-usage billing.
- **Slack:** a bot with `/hk` commands, buttons and 👍/👎 reactions. By default it only posts when you're away from the app.
- **Git:** commits on a `harness` branch with batched pushes.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.0_amd64.deb
```

Then open **Kaggle Harness** from the app menu. The setup wizard checks Claude, Kaggle, `gh` and the sandbox, and starts the service when you press Start. See `/usr/share/doc/kaggle-harness/install.md`.

Requirements: Linux (amd64) with systemd, bubblewrap, the Claude Code CLI logged in with a subscription, and the Kaggle CLI configured.

## Tested

- **Unit tests:** about 630 across the workspace.
- **Live end-to-end run:** a 3.5 h run on spaceship-titanic, with 52 experiments, gated submissions, a Slack round-trip, crash and upgrade recovery, and the endgame flow. See `docs/e2e-report.md` in the repository.

The sha256 checksum is in `kaggle-harness_0.1.0_amd64.deb.sha256`.
