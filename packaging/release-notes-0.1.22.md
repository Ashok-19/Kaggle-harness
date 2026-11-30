The app gets a Claude Code-style model picker, the missing settings and its first visuals. Upgrade if you run 0.1.21 or earlier, and restart the app.

## New in the app

- **Model, effort and turns per role, like Claude Code's picker.**
  - The models: Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5, and "More models" with the older versions.
  - Effort runs from low to max, checked per model. Max turns, too.
  - Defaults live in Settings › Models, and each competition's Settings tab can override them.
  - It covers every role: experimenter (and its escalation), strategist, fresh eyes, auditor, researcher, adapter author, discussion digester and the kickoff helpers.
  - **Fast mode is shown but locked** ("not allowed: zero extra spend"), since it bills usage credits. Every worker runs with fast mode explicitly off.
- **More settings, with limits the service enforces:**
  - competition: lanes, smoke rows, exact-objective verification settings, code-competition settings;
  - concurrency: Claude slots 2-4, Kaggle CPU sessions 2-5, GPU 1-2, applied at the next service start.
  - Loosening acceptance asks for confirmation, just like raising spend does.
  - Hidden values such as the score salt never reach the app.
- **Where an experiment stopped:** the experiment detail draws its checks in three bands (local, on Kaggle, the decision), with the failing check outlined and its numbers.
- **The Overview glance row:** a score sparkline, the last 30 experiments as status glyphs, and the champion.
- **The score chart** adds the public top-3 line, the target, and small per-task charts for exact-objective competitions.
- **A consistent visual language.** Every status has its own glyph shape as well as a colour, checked against colour-vision deficiencies in light and dark themes.

## Fixed

- **Settings are checked properly.** An unknown model string was accepted, and an out-of-range max turns was silently clamped. Both are refused now.
- **The ledger chart** no longer re-reads every event on each refresh.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.22_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.22_amd64.deb.sha256`.
