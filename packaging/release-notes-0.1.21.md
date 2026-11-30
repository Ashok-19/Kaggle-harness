Ideas are grouped into real families, and dead ones stop getting more ideas. Upgrade if you run 0.1.20 or earlier.

## New

- **Idea families are decided in code.** The strategist's free labels are reduced to a key: the task plus the label's head, without bracketed details. A new label joins an existing family of the same task when the wording mostly matches. On gq, 86 experiments under 72 different labels now fall into 56 families.
- **Only informative runs count.** Restarts, harness errors, the context ceiling and usage limits don't count against a family.
- **Every family gets a run before any gets a second.** Strategist ideas are ordered by the fewest informative runs on their family, then by priority. User and research shares are unchanged.
- **Dead families are closed.** A family with 4 or more informative runs, no promotion and no near-miss refuses new strategist ideas, unless the idea cites one of its experiments and says what is different. A near-miss on exact objectives is a banked own candidate within 0.1% of its task champion's cost. On gq this applies now to 3 families: dfthcsos approximation schemes, dqi search methods and invsqrt compilers.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.21_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.21_amd64.deb.sha256`.
