# Kaggle-harness

> **Not benchmarked. This is a hobby project.** It has not been measured against other
> harnesses or against a human baseline, so don't read anything here as a claim that it wins
> competitions.

An agent harness that works on Kaggle competitions on its own for days at a time. It drives the
unmodified `claude` CLI on your own Claude subscription, runs the heavy work on free Kaggle
kernels (and Colab), and keeps the agents pointed at the real objective: the private
leaderboard.

![Tour of the desktop app: overview, decisions waiting on you, kickoff contract, CV vs LB ledger, trajectory tree, live transcript, ideas and plan, records and the command palette](docs/demo.gif)

## What it does

- **Runs the loop in code, not in a prompt.** A Rust daemon (`harnessd`) owns the phases, the
  plan and the experiment cycle (write, lint, smoke, full run, score, audit). Agents are fresh
  `claude -p` workers that propose; the harness validates and commits.
- **Scores honestly.** Scores come from a harness-computed cell on a fixed split that the agents
  can't edit, and they are checked against the leaderboard. Guards look for leakage, fallbacks
  and fake gains.
- **Treats ML research as a first-class job.** A research lane reads the forum, public notebooks,
  past winning solutions and papers, and turns them into ideas with testable predictions.
- **Uses free compute.** Kaggle CPU kernels by default, GPU and TPU rationed, and Colab through
  its CLI. The local machine only does light checks, under cgroup limits.
- **Keeps you in charge of the important decisions.** The objective, changes to the validation
  scheme and the two final submissions always wait for you. You can approve them in the app, from
  the CLI, or with a 👍/👎 reaction in Slack.
- **Keeps a record.** Each competition lives in its own git repo, with one commit per experiment
  and tags for champions, leaderboard probes and finals. Data, predictions and secrets are never
  committed.

## Pieces

| Path | What |
|---|---|
| `crates/harnessd` | The daemon, the `hk` CLI and the MCP server that workers use to read and write state |
| `crates/hk-app` | Native desktop app (iced, GPU-rendered); a thin client over a local JSON-RPC socket |
| `crates/hk-ui`, `crates/hk-proto` | UI widgets, and the protocol types shared by the daemon and the app |
| `kit/` | Python kit: score cell, guards, leak scan, Kaggle and Colab job adapters |
| `prompts/` | Role prompts and brief templates |
| `packaging/` | `.deb` build, desktop entry, release notes |
| `docs/` | Architecture, design notes and research |

## Requirements

- Linux with systemd user units, cgroups v2 and bubblewrap
- The `claude` CLI, logged in with your own subscription
- The `kaggle` CLI 2.2.x, with a token
- A Rust toolchain to build from source
- Optional: the `colab` CLI and a Slack bot

## Quick start

```bash
packaging/build-deb.sh
```

```bash
sudo apt install ./target/debian/kaggle-harness_*_amd64.deb
```

```bash
hk service install
```

```bash
hk-app
```

Nothing starts on its own: there is no autostart entry, and the systemd units are never enabled.
Start the service from the app's service pill or with `hk start`, and stop it with `hk stop`.
The full guide, including upgrades, logs and uninstalling, is in [docs/install.md](docs/install.md).

## Read more

- [Architecture](docs/architecture.md)
- [Install and operations](docs/install.md)
- [Desktop app design](docs/app-design.md)
- [Colab](docs/colab.md)

## Lighter alternative

If you'd rather not run a daemon, the same workflows also exist as plain markdown agent skills
that work in Claude Code, Codex, Antigravity and other agents:
[Ashok-19/skills](https://github.com/Ashok-19/skills/tree/main/kaggle).

## Licence

[Apache License 2.0](LICENSE). You're free to use, change and redistribute it, commercially
too. Forks and redistributions must keep the [NOTICE](NOTICE) file, which credits this project
(https://github.com/Ashok-19/Kaggle-harness), and must say which files they changed.
