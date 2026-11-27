# 01 - Autonomous ML/Kaggle agent systems: where the gains come from

Date: 2026-11-28. Tags: **[verified]** = I read the primary source (arXiv HTML/abstract, official repo). **[unverified]** = snippet, secondary coverage, or self-reported only.
Caveat on all numbers: nearly every result is self-reported on MLE-bench (75 Kaggle comps, mostly older/simpler than live comps), one or a few seeds, and the leaderboard is frozen (see section 8).

## 1. System snapshot

| System | Search policy | Base model | MLE-bench (any medal, all 75) | Code / license |
|---|---|---|---|---|
| AIDE (Weco) | greedy tree (draft/debug/improve) | various | 16.9% (o1-preview) | MIT [verified: https://github.com/WecoAI/aideml] |
| AIRA-dojo (Meta, 2507.02554) | greedy / MCTS / evolutionary | o3, R1 | 31.6% (o3, greedy) | CC BY-NC 4.0 [verified: https://github.com/facebookresearch/aira-dojo] |
| AIRA2 (Meta, 2603.26499) | async steady-state evolution + ReAct operators | Gemini 3.x | MLE-bench-30 percentile rank 81.5% (24h), 83.1% (72h); not medal-rate | no repo found in paper [verified absence in text read] |
| ML-Master 2.0 (2601.10402) | phase-wise parallel plans + hierarchical memory | DeepSeek-V3.2-Speciale | 56.4% (24h, 3 seeds) | no license shown; EvoMaster claimed open-sourced 2026/03/24 [verified: https://github.com/sjtu-sai-agents/ML-Master] |
| MLEvolve (2606.06473) | Progressive Monte Carlo Graph Search | Gemini-3.1-Pro | 65.3% at 12h | Apache-2.0 [verified: https://github.com/InternScience/MLEvolve] |
| MARS / MARS+ (Google, 2602.02660) | cost-constrained MCTS + reflective memory | Gemini 2.5/3 Pro | 56.0% / 62.7% | github.com/jfc43/MARS, license not stated [verified paper claim] |
| MLE-STAR (Google, 2506.15692) | web-search init + ablation-driven refinement + ensembling | Gemini | 64% on MLE-bench Lite | paper CC BY; code link not on abstract page |
| R&D-Agent (Microsoft) | researcher/developer loop | o3 + GPT-4.1 | 30.2% | MIT [verified: https://github.com/microsoft/RD-Agent] |
| Famou-Agent 2.0 (Baidu) | evolutionary [unverified] | Gemini-3-Pro | 64.44% (top of clean board) | not found |
| AIBuildAI (UCSD, 2604.14455) | manager + sub-agents, multi-start local search, 7 repos/task | **Claude Opus 4.6** | 63.1% (v2 reportedly 70.7% [unverified]) | github.com/aibuildai/AI-Build-AI; software license unstated; v2 maybe gated [unverified] |
| KompeteAI (2508.10177) | tree + merge, LLM-predicted scoring to prune | Gemini-2.5-Flash | ~+3% over RD-Agent/AIDE/ML-Master (self-reported) | none found |
| AutoKaggle (2410.20424) | phase-based Reader/Planner/Developer/Reviewer/Summarizer | GPT-4-class | n/a | not checked |
| Agent K (2411.03562) | memory-driven "Kolb" experiential learning | not checked | claims Kaggle-GM-level (6 gold/3 silver/7 bronze) on Elo-MMR, self-reported [unverified] | not checked |

Leaderboard rows: https://github.com/openai/mle-bench [verified]. AIRA2/MLEvolve/MARS/ML-Master numbers from arXiv pages listed in the text below [verified]. Everything not marked was read directly.

## 2. Q1: Search policy and operators

- **The greedy vs MCTS vs evolution choice matters much less than the operators.** AIRA-dojo: with AIDE's original operators, MCTS and evolution gave no clear advantage over greedy; only with improved operators did MCTS reach ~47% any-medal vs 45.5% greedy (R1) - differences of 1-2 points on Lite, i.e. noise-level. Their own conclusion: operators were the bottleneck. Lite medal rate 39.6% -> 47.7% from best policy x operator combo. [verified: https://arxiv.org/html/2507.02554]
- **Standard operator set:** Draft, Debug, Improve, plus Memory (summaries of sibling/ancestor solutions), plus Crossover (AIRA-evo). [verified, same source]
- **AIRA2 replaced fixed prompts with ReAct sub-agents** (multi-step reason/bash/Jupyter trajectories ending in "submit"); mutation with 1 parent, crossover with 2 parents (p=15%), rank selection T=0.2, 8 workers x 1 H200. Removing ReAct costs 5.5 pts at 3h, 3.2 at 24h, 2.3 at 72h: **the benefit of agentic operators shrinks with time**. [verified: https://arxiv.org/html/2603.26499v2]
- **MLEvolve** adds graph reference edges: Draft/Improve/Debug + intra-branch reflection + cross-branch reference on stagnation (tau_branch=3, tau_global=6) + multi-branch aggregation; planner/coder split with Base/Stepwise/Diff coding modes. [verified: https://arxiv.org/html/2606.06473]
- **MARS:** UCT MCTS with Draft/Improve/Debug (debug up to 10 tries), reward includes a latency penalty; budget-aware variant 19.5% vs 16.1% effective-solution rate over vanilla. [verified: https://arxiv.org/html/2602.02660]
- **MLE-STAR:** ablation-driven refinement - measure which code block matters, then target it; plus web-search retrieval for initial models and a model-suggested ensembling step. [verified abstract only: https://arxiv.org/abs/2506.15692]
- **AIBuildAI** avoids formal search: a manager proposes 6-7 strategies, develops 3-4 in parallel repos, drops weak ones; Claude Opus 4.6 backbone. [verified: https://arxiv.org/html/2604.14455]
- **KompeteAI:** merging strong candidates and LLM-predicted pruning; ablation w/o merging 38.5% vs full (Lite, figure not extracted) and 4.1 vs 12.5 iterations in fixed budget with speedups. [verified: https://arxiv.org/html/2508.10177v2]

**Meaning for us:** pick the simplest policy (greedy/small population) and spend design effort on operators: draft, debug, improve, crossover/merge, ablation-guided refinement, ensembling. Fancy tree/graph search is optional.

## 3. Q2: Memory and context

| System | Between steps it keeps | Anti-pollution mechanism |
|---|---|---|
| AIRA-dojo | node tree; Memory operator summarises siblings (for draft/improve) or ancestors (debug) | scoped memory per operator [verified] |
| AIRA2 | program database (population, scores, artifacts on disk); sub-agents communicate only through it | each ReAct trajectory starts fresh with parent code+metadata; agents never see search/validation labels or self-score [verified] |
| ML-Master 2.0 HCC | L1 raw traces of the *current* plan; L2 one summary per finished phase; L3 cross-task (embedding, wisdom) pairs | at phase end an LLM compresses parallel trajectories into one L2 unit and **deletes the raw L1 traces**; L3 written only at task end, prefetched by cosine threshold. Peak context 200k+ -> ~70k tokens on one task [verified: https://arxiv.org/html/2601.10402] |
| MLEvolve | global memory of plan/outcome/analysis/feedback, hybrid lexical+FAISS retrieval, stage-aware query (plan when planning, error text when debugging) | retrieval not stuffing [verified] |
| MARS | last 30 lessons from comparing a solution against the best-known, filtered by a reviewer; agent must cite lessons it uses; 63% of used lessons come from other branches | [verified] |
| AIBuildAI | per-sub-agent context, isolated repo per candidate; manager reads artifacts/history | structured KB only proposed as future work [verified] |
| AIRA3 | forum posts + shared filesystem, no central controller | each agent in its own sandbox [unverified: secondary summaries of Meta thread, https://threadreaderapp.com/thread/2096271545589190927.html] |

HCC ablation (Lite, 22 tasks, one run each): any-medal full 72.7%; w/o L1 22.7%; w/o L2 59.1%; w/o L3 54.5%. Differences are 1-3 tasks, so suggestive, but removing raw working memory being catastrophic and phase summaries/cross-task wisdom each adding ~13-18 pts is the right ordering of magnitude. [verified, same source.]

MLEvolve ablation (Lite, 22 tasks): full 81.8% medal; w/o MCGS 68.2; w/o memory 68.2; w/o adaptive coding 72.7. [verified]

**Meaning:** every strong system treats context as a managed resource: fresh context per attempt, structured summaries at phase boundaries, retrieval scoped to the operator, raw logs deleted/offloaded. None relies on one long session.

## 4. Q3: Where do the gains come from (ablations)

Best controlled evidence is AIRA2 (percentile rank, 24h / 72h) [verified, https://arxiv.org/html/2603.26499v2]:
- Full (Gemini 3.0): 71.8 / 76.0. Newer backbone (Gemini 3.1): 81.5 / 83.1. So **base-model upgrade alone ~ +10 pts** (different run, same system).
- 1 GPU (1 worker): 56.8 / 63.5; 4 workers: 71.2 / 76.5; 8 workers: 71.8 / 76.0. **Parallelism helps a lot from 1 to 4, nearly saturates from 4 to 8.**
- No evaluation protocol fix (no HCE): 56.8 / 56.3 (i.e. flat with time: no gain from more hours). HCE worth +13.0 at 24h, +18.4 at 72h.
- No evolution (best-of-K with fresh agents): 64.0 / 65.2 (about -8 / -11).
- No sub-agents/ReAct: 68.6 / 73.7 (-3 / -2).
- Fitted scaling law is log in both time and agent count (R^2 0.98 for one backbone, transfer R^2 0.92 with 3.6-pt RMSE). Returns are logarithmic: doubling time or workers gives constant small increments, not a plateau but sharply diminishing. Paper cautions true overfitting may emerge at more compute.

Ranking by effect size in this one study: **reliable evaluation protocol > parallelism (first few workers) ~ base model > evolutionary reuse of parents > agentic operators**. The prompts themselves are not ablated anywhere I found; operator/ReAct is the nearest proxy.

AIRA-dojo: the same model+operators moved from 16.9% (AIDE, o3) to 31.6% (AIRA greedy, o3) on full MLE-bench with search policy roughly constant, so **scaffold/operator engineering was ~15 pts** at that point. [verified]

MLE-bench leaderboard shows backbone effect too: Famou 59.56% (Gemini 2.5 Pro) -> 64.44% (Gemini 3 Pro). [verified: https://github.com/openai/mle-bench]

Time plateau: AIRA-dojo shows validation scores rising with time while test plateaus/declines in long runs (90-120h) [verified]; AIRA2 says that was evaluation noise and that with a hidden consistent evaluation performance keeps increasing to 72h (modest: +1.7 pts from 24 to 72h for Gemini 3.1). [verified]

## 5. Q4: Validation-to-test generalization gap

- AIRA-dojo: choosing the final node by test score instead of validation score would add 9-13 absolute points; best-of-top-3-by-validation recovers ~10%; selection of nodes during search by test would add 9.4-16.6 points depending on the agent. All agents return the highest-validation node. [verified: https://arxiv.org/html/2507.02554]
- AIRA2's fix (HCE): labels split once 80/10/10 into train / **search** / **validation**; agents see train only; search split drives fitness but is hidden from the agents; validation is used only for final selection; the orchestrator scores every candidate in a separate container (agents never self-report metrics; a bug where log-loss silently returned 0.0 on LMSYS shows why). Selecting on the search split performed about as well as on unseen validation in their runs. [verified: https://arxiv.org/html/2603.26499v2]
- MARS: hidden test never observed; if no validation provided, create an 80:20 stratified/group split and check for leakage. [verified]
- MLEvolve: a Data Leakage Agent checks splits; final-selection rule not described. [verified] KompeteAI: Validator Agent + Baseliner agent that re-partitions if the split looks bad. [verified]
- ML-Master 2.0 and AIBuildAI do not describe split construction or final selection beyond "validation metric". [verified absence]
- Adaptive Proxy Evaluation (ICML 2026 workshop, not main conference): external layer scores all candidates under identical conditions and raises fidelity (longer training, more data) as search converges; implemented in MLEvolve; headline: Ventilator Pressure MAE 0.1354 in 12h. Fragmentary abstract only, no code. [verified abstract: https://icml.cc/virtual/2026/74826; workshop poster, not full ICML paper]
- MLE-World (arXiv 2610.37175): Qwen3.5-4B fine-tune predicts a program's terminal output (errors, logs, validation score) with confidence; matched real output on 77.9% of held-out programs vs 41.1% for large prompted LLMs; guided search up to +22.1% mean performance with less execution; only 17 Lite tasks, predictor trained on 497k programs from those same tasks [verified abstract: https://arxiv.org/abs/2610.37175; 497k from unverified aggregator]. Related: LLM pairwise prediction without running is only ~61% accurate (random 50%), and top-1 among 5 only 31% [verified: https://arxiv.org/html/2601.05930]; also a paper arguing predicting reward not world [unverified snippet, arXiv 2610.38439].

**Kaggle-specific implication:** on a real competition the Kaggle public LB is a tiny, noisy third signal (and a Kaggle-submit budget of ~5/day is the only "test" feedback). The system must control selection leakage itself.

## 6. Q5: AIRA3 and off-the-shelf coding agents

All details are from Meta's X thread (via unrolled copy) and secondary write-ups; I could not find a paper or blog (ai.meta.com/blog/aira3 returned 404), so treat as **[unverified]**, self-reported by Meta.
- Entered in June 2026 in a live NVIDIA Kaggle competition (fine-tune a 30B Nemotron model for reasoning); placed 8th of ~4,000 teams (gold), graded on a private test set. [https://threadreaderapp.com/thread/2096271545589190927.html ; https://digg.com/ai/u9squzzd]
- **No central controller / no outer planner.** Many long-running agents, each = a model + a coding harness, in isolated sandboxes; coordination only through a **forum** (hypotheses, findings) and a **shared filesystem** (artifacts). Each agent chooses what to build on. [same thread; https://explainx.ai/blog/meta-aira3-gold-medal-nvidia-kaggle-nemotron-2026]
- Live gold entry = ensemble of **GPT 5.5 in OpenCode + Claude 4.8 in Claude Code** (names as reported by the thread). Post-hoc: Muse Spark 1.2/MuseCode gold; Muse Spark 1.1 and GLM 5.2 in OpenCode silver. Claimed time to gold cutoff ~2-3 days for the live ensemble vs ~6-7 days for single-model post-hoc runs (explainx, secondary). Mixed-model ensemble reaching gold faster is one data point, n=1.
- A secondary summary says Meta's Rishi Hazra confirmed it built on a publicly shared midpoint-winning solution [unverified; snippet only]. So the win was not from scratch.
- Not released; no compute numbers; "no manager agent" is the thread's framing, so don't over-read it: the forum + filesystem is still a coordination layer.
- Because the thread says "ensemble" of two different-vendor workers, **we cannot copy the mixed-vendor part** (Claude only). Single-vendor post-hoc runs took longer, but those were weaker models, so no inference about Claude-only is safe.

## 7. Q6: Open source and reuse

| Item | License | Reuse for us |
|---|---|---|
| aira-dojo | CC BY-NC 4.0 (+third-party file) | non-commercial OK for solo competitor, but ideas > code; contains operator/policy abstractions and Apptainer superimage design |
| MLEvolve | Apache-2.0 | best code reuse candidate (memory retrieval, planner/coder split, MCGS); config targets Gemini/OpenAI-compatible; Claude not listed [verified] |
| AIDE | MIT | tiny baseline/greedy tree loop |
| R&D-Agent | MIT | Kaggle scenario with Kaggle CLI integration, useful reference |
| ML-Master / EvoMaster | no license visible | read paper; do not copy code |
| MARS | repo claimed, license unstated | prompts in appendix H are worth reading |
| MLE-STAR | code location unverified (404 for adk-samples path I tried) | re-implement the ablation-refinement idea |
| AIBuildAI | unstated | its Claude-backed manager pattern is the closest to our setting |
| MLE-World, APE, AIRA2, AIRA3, KompeteAI | no code found | ideas only |

Note nearly all open code assumes API-billed models, Docker/Apptainer and big GPUs (H100/H200 x1-8; AIBuildAI used one A100). None targets Kaggle kernels or Claude subscription limits.

## 8. MLE-bench leaderboard state

[verified: https://github.com/openai/mle-bench]
- Not accepting new submissions (maintainer note dated 2026-04-24) while a fairness process is designed.
- Top "main" rows (All %): Famou-Agent 2.0 (Gemini-3-Pro) 64.44 @24h; AIBuildAI (Claude-Opus-4.6) 63.11; MARS+ 62.67; MLEvolve 61.33 @12h; PiEvolve 61.33.
- Entries with **"Test-set feedback"** are listed separately as not directly comparable: Disarray (Claude/GPT/Gemini ensemble) 77.78; LoongFlow (Gemini-3-Flash) 62.66. A secondary article says Disarray used binary private-test feedback and external data and that a "no private LB" track was added March 23 [unverified: https://www.besthub.dev/...]. Lesson: **the ~13-point gap between "clean" best (64) and test-feedback best (78) is the size of the benefit of grading against held-out data** - in Kaggle that is the public LB, and it is legal for us to use as one signal.
- Some entries padded incomplete seeds with failing scores; known task leaks (random-acts-of-pizza, dog-breed) exist. Benchmarks are old competitions where LLMs may have seen winning solutions.

## 9. Implications for Kaggle-harness

1. **Spend the design budget on evaluation integrity, not search sophistication.** Adopt AIRA2's HCE: a once-fixed train/search/validation split per competition (fixed seeds, CV folds for tabular), a harness-owned scorer that runs candidates in a separate process and returns only the number, agents never self-report or see the selection split. This is the largest measured effect (+13 to +18 pts) and is exactly what stops "validation up, test down" in long runs.
2. **Treat the Kaggle public LB as a rationed, third signal.** Submit only candidates that win on the hidden validation split; log (cv, search, lb) triples; flag a candidate whose LB moves against CV. Never tune against LB (the Disarray lesson: test feedback inflates by ~13 pts and is not generalizable to private LB).
3. **Per-attempt fresh context, state in files.** Every worker run starts from a compact brief (objective, rules, metric, split, best-so-far, lessons) plus the parent code; raw logs go to disk; at the end of each phase a summarizer writes one L2-style note and the raw trace is dropped (HCC). This directly attacks the user's drift problem: the objective lives in a pinned file re-injected each attempt, not in a long conversation.
4. **Keep the policy simple: population + operators.** Implement greedy/small-population evolution over a program database with operators: draft, debug, improve, crossover/merge, ablation-guided refinement (MLE-STAR), ensemble. Make operators ReAct-style workers but cap their autonomy, since their benefit shrinks with time (5.5 -> 2.3 pts) while evaluation reliability does not.
5. **Use Claude Code (or SDK) workers as the operators inside our own outer loop, as AIRA3 did, but with a controller we own.** The outer loop holds the objective, budget, split, scorer, program DB and selection; workers hold only a task. Use a shared forum/notes file between concurrent workers as a cheap AIRA3-style knowledge channel. Caution: AIRA3's no-controller claim is unverified and its gold was an ensemble including a non-Claude model with a public solution as a starting point; do not assume Claude-only matches.
6. **Budget by returns, not hope.** Gains are logarithmic in time and parallel agents; 4 workers get most of the benefit of 8. With 2-3 competitions and Kaggle's GPU quota, favour ~3-4 concurrent attempts per competition and stop-and-reallocate rules when the best-so-far has not improved over N attempts. The subscription's rate limits are the binding resource, so allocate tokens to the competition with the best marginal gain.
7. **Cheap local pre-screening, not a learned world model.** MLE-World needs a trained 4B model and 17-task distribution; LLM pairwise prediction is only ~61% accurate. Better: smoke-test on tiny subsamples locally (4GB GPU) for crash/format errors before spending a Kaggle kernel run, and rank by cheap proxy then confirm with higher fidelity as search converges (APE idea).
8. **Cross-competition memory (L3) is a modest, real win but write it only at completion.** Store distilled lessons per competition type (tabular, CV, NLP) and retrieve by similarity; also borrow MLE-STAR's retrieval of public Kaggle notebooks/discussions as the initial draft step, which is the very thing a human medalist does and which AIRA3 apparently benefited from.

## Gaps I could not close
- AIRA3 has no paper or blog I could read; all details are secondary or an unrolled X thread; model names ("Claude 4.8", "GPT 5.5") are as reported.
- AIBuildAI v2 (70.7%) and the MLE-STAR code location are unverified; AutoKaggle and Agent K were only searched, not read; Famou and PiEvolve methods not found.
- Prompt-level ablations are essentially absent from the literature; the evidence for "prompts matter" is indirect.
- None of these results were run with Claude subscription limits or Kaggle kernels, so transferability to our constraints is untested.
