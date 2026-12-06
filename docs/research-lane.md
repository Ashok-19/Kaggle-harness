# Research lane

This design comes from an Opus review with web research (2026-11-29). The user gives the research lane equal priority with the competition mechanics, and decided (2026-11-29) to build both P0 and P1.

## Starting point: the evidence

- **Kaggle podiums.** Papers directly decided 3 of 42 podium results ([02](research/02-how-top3-is-won.md)). Winners borrow released code and checkpoints, not methods that exist only in a paper.
- **Top agent systems.** AIRA-dojo, ML-Master and R&D-Agent do no paper retrieval in their MLE-bench loops. ML-Master 2.0's biggest ablation loss came from dropping its cross-competition memory: one run fell from 72.7% to 54.5% medals.
- **Documented failures.** Research agents fail by inventing citations, rubber-stamping novelty, inventing datasets and inventing ablations.

So the lane is cheap, starts from questions, is verified in code, and is measured. It reads past solutions and released code first and papers second. Papers matter most in LLM and reasoning, science, and optimisation competitions.

## Researcher role

### Triggers (decided by the harness)

1. **Onboarding priors**, run once. Sonnet, medium effort. It searches past writeups by domain and uses the matching domain block of the priors library. Output: 3–6 ideas with sources, plus a priors card.
2. **`research_ask` from the strategist.**
   - Arguments: `question`, `decision_hook` (the queued idea id or plan bet it informs) and `kill_by`.
   - A question without a hook is refused. At most 1 per strategist run and 3 open at once.
   - Opus, medium effort.
3. **Stall or minor-gain trap.** The harness writes the question from the champion family and the stalled lever. It replaces the third diverge run in a row.
4. **Post-close sweep.** It compares this competition's top-3 writeups with our ledger, writes a "what we missed" record, and feeds the L3 priors with the user's approval.

Reproduce-first is an experiment, not a researcher run.

### Tools

| Tool | Notes |
|---|---|
| `paper_search` | Ids only. Never fetches. |
| `paper_read` | Ids only; the harness builds every URL. |
| `code_search` | Ids only. |
| `kaggle_read` | Gains `kind=writeups`. |
| `analysis_run` | Applicability checks on our data. |
| `research_record` | Writes to the research memory. |
| `idea_propose` | The normal idea gate. |

It gets no Bash and no Write. WebSearch is for finding ids only.

WebFetch moves away from the strategist, so all fetched text sits in this one role.

### Budgets per run

| Limit | Value |
|---|---|
| Searches | ≤ 6 |
| Section reads | ≤ 6 (about 3 papers) |
| Code searches | ≤ 4 |
| Kaggle reads | ≤ 6 |
| Turns | ≤ 25 |
| Peak context | ≤ 300k (the shared context ceiling) |
| Total tool output | ≤ 30k |

### End-of-run contract (checked by the daemon)

A run must end in one of:
- at least 1 accepted idea with verified refs;
- a tombstone draft;
- a `no_fit` record naming at least 2 candidates, each with the fact that rules it out.

Anything else is `research_empty`. Two empties close the question for good.

## Tools in detail

### `paper_search`

- Backends:
  - Semantic Scholar: search, plus snippet search for passage-level questions;
  - arXiv: canonical ids and versions;
  - Hugging Face Papers: `githubRepo` and linked models. These replace Papers with Code, which shut down in 2025; its last snapshot survives as `pwc-archive`.
- Rate limits are per-backend token buckets: arXiv 1 request per 3 s, Semantic Scholar 1 per second with a free key.
- Ids are deduplicated to one canonical form.
- Ranking is deterministic: code exists, then weights exist, then log of influential citations, then recency. The model only breaks ties.
- Output is one line per paper with the `tldr`, about 1k tokens in total.
- OpenAlex is skipped: it is now metered and adds little for ML.

### `paper_read`

- The first call returns the table of contents and the abstract. After that, one named section per call, at most 6k characters.
- Sources, in order:
  1. arXiv HTML (structured);
  2. `pdftotext`.
  (GROBID was removed in wave 2: it started a 4 GB container on the owner's desktop. Cached docs with `source: "grobid"` still load.)
- Results tables are kept as text.
- The cache is global, shared across competitions: `global/papers/<id>v<N>/`.

### `code_search` (P1)

- GitHub repository search, plus repo links from Hugging Face Papers.
- Returns stars, last push, the SPDX licence, the README, the file tree and one file of at most 300 lines.

### Writeups

- `kaggle forums topics list --category competition_write_ups -s <terms>`.
- Plus the competition's own top topics.
- Meta Kaggle title index (P1).

## Research memory

The memory is three append-only files. It's fed into briefs by code; no store is queried by the model.

**`research/papers.jsonl`**
- id, with existence verified;
- the method;
- the claim: gain, metric and setting, plus a verbatim quote of at most 300 characters with its section;
- strength:
  - A: used on a Kaggle podium, or replicated;
  - B: paper with an ablation and code;
  - C: paper only;
  - D: blog;
- applicability: compute and rules are computed by the harness; data and metric must cite a fact id;
- status: candidate, adopted, rejected or tombstoned;
- the question id.

**`research/claims.jsonl`**
- An observation needs a quote, a topic id or an experiment id.
- An inference lists the observation ids it derives from.

**`research/questions.jsonl`**
- The question, its hook and its status.
- Its outcomes: the ideas it produced, their experiments and their Δ. This chain is the attribution record.

**What goes into briefs**
- **Strategist:** a RESEARCH section of at most ~800 tokens:
  - open questions;
  - adopted and fitting candidate papers, by strength;
  - rejected papers, one line each;
  - the research hit rate.
- **Experimenter on a research idea:** a paper card only:
  - the method;
  - the quote;
  - `repo@sha` and its licence;
  - the minimal-test target.

  Never the paper itself.

**Freshness**
- Paper facts don't decay.
- Applicability goes stale when the family or phase changes.
- A newer arXiv version supersedes the older one.
- Our measured Δ supersedes the paper's claimed gain.

**L3 priors** (`global/priors/<domain>.jsonl`)
- Each row records a technique, the conditions it needs, the podium topics where it decided, and our measured Δ.
- They are written only after a competition closes, as a diff the user approves.
- They hold text about techniques only, never competition data.

## From method to experiment

**Idea gate for research ideas.** A `Research` idea needs:
- at least 1 verified ref;
- a lever category (ARCH, PL, EXT, DI, PP, CV or ENS);
- a GPU-hour estimate;
- an ablation plan;
- a pre-registered test stated in seed σ.

**Reproduce-first.** A single-change transfer test on the champion's parent: smoke run, then full run. It uses official code and weights where they exist. It is never a replication of the paper's headline number; agents replicate only about 21–26% of a paper (PaperBench). A method is stacked only after it passes.

**Tombstones.** A failed method's tombstone carries:
- the paper id;
- the measured Δ with its CI;
- the scope: family and setting.

Proposing the method again requires naming the condition that has changed. A run that ends `debug-failed` counts as unresolved: one Opus retry, then the tombstone "infeasible in budget".

**Slot shares.** There are two budgets.
- **Claude budget for research runs:** 1 at a time, at most 15% of the five-hour window.
- **Dispatch share for `Research` ideas:**

  | Phase | Research runs per day | Dispatch share |
  |---|---|---|
  | Onboard and early Explore | 3 | 25% |
  | Explore | 3 | 15% |
  | Exploit | 1 | 10% |
  | From T-7d | 0 | 0% |

  The post-close sweep is exempt.
- **Explore phase:** at least half of research ideas must change a lever or the family.

**Payoff review.** After 10 research experiments, the research hit rate is compared with the strategist's own and the user is alerted. The share is never shrunk automatically.

## Quality guards

- **Existence.** Every cited id is resolved in batch through Semantic Scholar or arXiv. A title on its own goes through search-match. An unresolved id is refused when it is recorded.
- **Claim matches source.**
  - The quote must be a substring of the cached section.
  - The claim's numbers must appear in the quote.
  - The auditor sees the paper card when it audits a research idea.
- **Rules and licences.**
  - The idea must fit `external_data` and `allowed_sources`. For internet-off reruns, weights are attached as a dataset.
  - Licence allowlist: MIT, Apache-2.0, BSD, CC-BY, CC0.
  - OpenRAIL, Llama/Gemma and non-commercial licences open a user gate.
- **Prompt injection.**
  - The researcher passes ids only; the harness builds every URL.
  - Hidden HTML is stripped. Lines that look like instructions are flagged and dropped. Fetched text is wrapped as data.
  - Output only goes through schema'd tools, and the provenance check covers idea text.
- **Payoff.** `hk research` reports runs, tokens, ideas, experiments, hit rate, and accepted Δ for research versus other sources. Leave-one-out ablations at promotion attribute gains to their source.

## Plan

**P0**
- `research_ask`, the questions store, and the researcher role with its triggers and end-of-run contract.
- Writeups through `kaggle_read`.
- `paper_search` (Semantic Scholar, arXiv, Hugging Face).
- `paper_read` (arXiv HTML, then `pdftotext`) with the global cache.
- `papers.jsonl` and `claims.jsonl` with existence and quote checks.
- The `Research` share in `pick_next`, the gate changes, and scoped tombstones.
- The RESEARCH section in the strategist brief.
- WebFetch moved off the strategist.

**P1**
- GROBID (removed in wave 2).
- `code_search` with the licence allowlist and repo pinning.
- Snippet search and recommendations.
- `pwc-archive` lookup.
- The post-close sweep into L3.
- The `hk research` report and an A/B test of the lane on and off.
- Meta Kaggle title index.

**Not built.** Vector stores of papers; LLM summaries of whole papers; automatic novelty checks; replication of headline numbers; GPU OCR; OpenAlex; literature-review write-ups; agent debates; a researcher that writes code.

## Status (2026-11-29)

Built: P0 and P1, in `crates/harnessd/src/research/` (guards, net, search, read, code, store, memory, gate, lane, priors, analysis), wired into `server.rs` (tools, budgets, `research_ask`, the researcher's tool set and WebFetch allowlist), `ideas.rs` (gate, scoped tombstones, the Research share in `pick_next`), `context.rs` (RESEARCH section, researcher brief, paper cards for the experimenter and the auditor) and the daemon (one call per trigger). `hk research <slug>` prints the report; `hk research questions|on|off|domain|key|run`.

- **Semantic Scholar.** Without a key the shared pool answered 429 on almost every call while this was built, so searches and existence checks fall back to arXiv and Hugging Face, and snippet search and recommendations usually fail. A free key fixes this: `hk research key set` (stdin) or the app's `secrets.set semantic_scholar`.
- **GROBID** was removed in wave 2 (it started a 4 GB container on the owner's desktop). PDFs go to `pdftotext`; arXiv HTML covers most recent papers.
- **pwc-archive** is read through the Hugging Face datasets server, one filtered query per paper; nothing is downloaded.
- **Not built: Meta Kaggle title index.** `ForumTopics.csv` is 73 MB and `Competitions.csv` 191 MB, which is not small. `kaggle_read kind=writeups` (`forums topics list --category competition_write_ups`) covers write-up titles instead.
- **Debug-failed retry.** The retry is an ordinary queued research idea at priority 1. `step.rs` already escalates to Opus after a loop. A second debug-failed run writes the "infeasible in budget" tombstone.

First real run (titanic, onboarding priors, Sonnet medium): 6 tool calls, 7 turns, 1.9k output tokens, 58k input (77% cache reads), peak context 13.6k, $0.078. Contract met: 2 research ideas (refs `kaggle:231460`) and a priors card. Two problems found and fixed: `analysis_run` could not import pandas (user site-packages were disabled by `-I`), and the researcher brief did not show what the ledger already had. It re-proposed the champion's WCG rule as i0009.
