# 02 - What actually decides 1st-3rd place (2024-2026)

Researched 2026-11-28. Tags: **[verified]** = I read the primary or near-primary page. **[unverified]** = snippet, secondary, or self-reported.

## 0. Method limits (read first)

- **Kaggle writeup pages cannot be read by my fetcher.** Pages under kaggle.com/competitions/*/discussion return only a title. The one title I got was "1st Place Solution: Distill is all you need" for LMSYS (https://www.kaggle.com/competitions/lmsys-chatbot-arena/discussion/527629). So every row below rests on NVIDIA blogs, organizer reports, arXiv, Google blogs, or third-party summaries, not on the winner's own Kaggle post.
- **I did not reach 25-30 rows.** I have 17 competition rows, plus 3 shake-up case studies used in section 4. Several 2024-26 competitions (Jane Street, AES 2.0, Lux AI S3, Konwinski, Code Golf, MAP, CIBMTR, BELKA) returned no usable writeup text, so they are listed as gaps rather than guessed.
- **The sample is biased.** NVIDIA-authored sources are over-represented because they are readable. Tabular Playground wins and LLM-synthetic-data wins are therefore over-counted. Treat the tally as directional.

## 1. Top-3 table

"Margin" is the main reason given by the source, not necessarily a measured ablation. No source I read gives ablations that isolate the deciding factor.

| # | Competition (end) | Place | Domain | Deciding margin | Status / source |
|---|---|---|---|---|---|
| 1 | AIMO Progress Prize 1 (2024) | 1st Numina | LLM math | External/pretrained plus data: DeepSeekMath-7B fine-tuned on tool-integrated reasoning (TIR) data. SC-TIR decoding (48 samples, code execution, majority vote) cut variance. CV design: four internal validation sets, because the leaderboard had only 50 problems and 2 submissions/day. RL, merging and larger models did not help. 29/50 private. | [verified] https://huggingface.co/blog/winning-aimo-progress-prize |
| 2 | AIMO Progress Prize 2 (Apr 2025) | 1st NemoSkills | LLM math | Distillation at scale: 2.2M DeepSeek-R1 CoT solutions into Qwen2.5-14B, then TIR fine-tune, then CoT/TIR linear merge. Plus inference engineering: FP8, speculative decoding, early stop at 4 agreeing answers. 34/50 private on 4x L4. | [verified] https://arxiv.org/pdf/2504.16891 (section 6, read via text extraction); https://blogs.nvidia.com/blog/reasoning-ai-math-olympiad |
| 3 | LMSYS Chatbot Arena preference (2024) | 1st | NLP | Pseudo-labeling/distillation: 70B-class teachers (Llama3-70B, Qwen2-72B) in 5-fold, distilled into Gemma2-9B, LoRA-averaged. 8x A100 cluster. | Title [verified]; details [unverified] https://nebius.com/blog/posts/chatbot-arena-competition-review |
| 4 | ARC Prize 2024 | 1st ARChitects, 53.5% | Reasoning | Novel approach: test-time training on a pretrained LLM. Report names TTT the standout technique. MindsAI scored 55.5% but did not open-source, so it was ineligible. | [verified] https://arxiv.org/html/2412.04604v2 |
| 5 | ARC Prize 2025 (Nov 2025) | 1st NVARC, 24.03% private | Reasoning | Synthetic data (staged puzzle generation with open models) plus TTT, on a 4B model. Reasoning moved offline into the data pipeline because heavy methods did not fit the Kaggle runtime. 1,455 teams. | [verified] https://arcprize.org/blog/arc-prize-2025-results-analysis ; https://developer.nvidia.com/blog/?p=109968 |
| 6 | ARC Prize 2025 | 2nd ARChitects, 16.53% | Reasoning | Novel architecture: 2D-aware masked-diffusion LLM with recursive self-refinement. | [verified] https://arxiv.org/html/2601.10904 |
| 7 | Eedi Mining Misconceptions (2024) | 1st MTH 101 | NLP/education | External/pretrained: two Qwen retrievers (LoRA, contrastive) on ~10k synthetic plus 1.8k real examples, then reranking with Claude-written student rationales. | [verified, organizer blog] https://www.eedi.com/news/from-wrong-answers-to-real-insights-how-we-used-a-kaggle-challenge-to-map-student-misconceptions |
| 8 | NVIDIA Nemotron Model Reasoning Challenge (2026) | 1st "re", 2nd vli, 3rd YS-L | LLM fine-tuning (LoRA rank 32 or less) | Synthetic problems with solver-generated, audited traces. "Verified traces matter more than unfiltered scale." Per-task validation. Yurnero was 2nd public and 6th private. | [verified] https://developer.nvidia.com/blog/lessons-from-the-leaderboard-what-5000-kagglers-taught-us-about-improving-ai-reasoning/ |
| 9 | Stanford RNA 3D Folding (Sep 2025) | 1st john, 2nd odat, 3rd Eigen | Science/CV-like | External data/templates: template-based modeling beat deep learning. A TBM-only variant of john's entry scored 0.593 vs 0.577 for the hybrid. Top 3 were statistically indistinguishable. 1,700+ teams. | [verified] https://pmc.ncbi.nlm.nih.gov/articles/PMC12776560/ |
| 10 | NeurIPS Open Polymer Prediction (Sep 2025) | 1st James Day | Chemistry/tabular | External data: self-generated MD-simulation labels for 1,116 polymers, ensemble-error data filtering, BERT pretrained on synthetic labels, polyBERT+AutoGluon+Uni-Mol ensemble. Report says Tg correction relied on public-LB probing and is fragile. Public Tg mean ~102.9 vs private ~179.8. | [verified] https://arxiv.org/html/2512.08896 |
| 11 | BirdCLEF+ 2025 | 1st | Audio | Pseudo-labeling: multi-iteration noisy student on unlabeled soundscapes, plus engineered inference (overlap averaging, smoothing). Top 10 within 0.9%. | [unverified] third-party deck https://www.lamsade.dauphine.fr/~ebenhamou/Becoming_a_Kaggle_Master/static/slides/Birdclef_2025_top3_solution_review.pdf |
| 12 | Playground S5E2 Backpack Prices (Feb 2025) | 1st Deotte | Tabular | Data insight at throughput: 10,000+ engineered features tested on GPU, best 500 into XGBoost. Used the original dataset's prices and digit extraction of weight capacity. Nested-CV target encoding. | [verified] https://developer.nvidia.com/blog/grandmaster-pro-tip-winning-first-place-in-kaggle-competition-with-feature-engineering-using-nvidia-cudf-pandas |
| 13 | Playground S5E4 Podcast Listening Time (Apr 2025) | 1st Deotte | Tabular | Ensemble scale: 3-level stack, 75 models picked from ~500 experiments. Diversity came from four target framings (direct, ratio, residual, imputation). CV RMSE 11.54 vs private 11.44. | [verified] https://developer.nvidia.com/blog/grandmaster-pro-tip-winning-first-place-in-a-kaggle-competition-with-stacking-using-cuml/ |
| 14 | Playground, Predict Calorie Expenditure (2025) | 1st | Tabular | Ensemble: hill climbing over XGBoost, CatBoost, NN, linear. | [verified, one-line mention] https://developer.nvidia.com/blog/the-kaggle-grandmasters-playbook-7-battle-tested-modeling-techniques-for-tabular-data |
| 15 | Playground, Rainfall (2025) | 2nd | Tabular | Diverse baselines: GBDT/NN/SVR ensemble. The playbook says a plain SVC baseline would have placed near the top. | [verified] same playbook page |
| 16 | Playground S6E3 Telecom Churn (Mar 2026) | 1st Deotte, AI-assisted | Tabular | Ensemble scale plus distillation: 4-level stack of 150 models selected from 850 experiments. See section 7. | [verified] https://developer.nvidia.com/blog/winning-a-kaggle-competition-with-generative-ai-assisted-coding/ |
| 17 | CMI Detect Behavior with Sensor Data (Aug 2025) | gold, individual (rank not stated) | Time series | Hand-built IMU features plus post-processing that balances predictions per gesture per subject. A forum comment claims the 1st-place winner used LLM agents to write code. No confirmation found. | [unverified] https://speakerdeck.com/rist/cmi-detect-behavior-with-sensor-data |

**Gaps (no usable writeup text found):** Jane Street Real-Time Forecasting, AES 2.0, Lux AI S3, Konwinski/K Prize, Google Code Golf, MAP Math Misunderstandings (sources conflict on the 1st-place model: Eedi-style Qwen vs a Zenn post citing Qwen3-32B/GLM-Z1-32B), CIBMTR HCT survival (gold team post only), BELKA (Victor Shlepov 1st, writeup at kaggle.com/competitions/leash-BELKA/discussion/519020 not readable). AIMO3 (2026): winner not identified. Sources only show a 47/50 score and a "big shake" (see section 4).

## 2. Tally (primary label per row, 17 rows)

| Category | Count | Rows |
|---|---|---|
| Pseudo-labeling / distillation / synthetic data | 5 | 2, 3, 5, 8, 11 |
| External data or pretrained models | 5 | 1, 7, 9, 10, 4 (pretrained LLM plus TTT) |
| Ensemble scale / compute | 4 | 13, 14, 15, 16 |
| Data insight (feature search at throughput) | 1 | 12 |
| Novel architecture | 1 | 6 |
| Post-processing / metric optimization | 1 | 17 (unverified) |
| CV design | 0 primary | secondary in rows 1, 8, 10 |
| Leak | 0 | none found in verified sources |

Reading of the tally:

- **Leaks and pure CV cleverness do not show up as the primary margin in anything I could verify.** CV design appears as a necessary condition (AIMO1's internal sets, Nemotron per-task validation), not as the winner.
- **Two regimes.**
  - *Tabular Playgrounds* (rows 12-16): experiment throughput is the lever. Deotte states "speed is key" for exploring many level-1 models. The ideas are standard (GBDT/NN diversity, target reframing, hill climbing, stacking), and the win comes from running hundreds of them on GPU.
  - *LLM, reasoning, science competitions* (rows 1-11): a single structural idea decides it. It is usually a data-generation pipeline with verification (distill, synthesize, pseudo-label), an external data source, or a test-time method. Throughput then executes the idea.
- **Answer to "ideas or throughput?"** Neither alone. Ideas pick the regime and the pipeline-level lever. Throughput decides who finishes inside it. In the verified agent case (section 7), the human chose ideas and agents supplied throughput.
- **Agents are not yet a source of working novelty.** "Can LLM Agents Discover?" tested AIDE and AIRA-Dojo on 10 MLE-Bench tasks. Agents showed more novelty than medal-winning humans but lower performance, and their creativity declines as they move from exploration to exploitation. Abstract only [verified]: https://arxiv.org/abs/2608.30047

**Design meaning:** The harness needs two tracks. A throughput engine for tabular and ensemble work. A pipeline-level idea search for LLM and science work, with verification as the gate.

## 3. What the verified wins have in common

- **Verification beats volume.** Nemotron winners: verified traces over unfiltered scale. Polymer winner: filtered by ensemble error. BirdCLEF review: pseudo-labels hurt if filtering is weak.
- **Compute is rarely the binding constraint in code competitions.** AIMO2 ran on 4x L4 and NVARC used a 4B model. The heavy compute (R1 distillation, NeMo pipelines) was spent before submission, on the team's own hardware. We do not have that hardware. Our Kaggle-kernel budget favors tabular, small-model, and inference-side tricks.
- **Standardized artifacts.** Deotte's runs saved OOF and test predictions to NumPy files with a naming scheme, which made ensembling mechanical.

## 4. Endgame patterns

**Shake-up evidence**

- **CMI Problematic Internet Use (2024).** The organizer-side analysis says top-10 teams averaged 212 public submissions but only 64 private. It also cites unstable threshold optimization, train/test missing-rate mismatch (3% vs 40-50% on one feature), and a bug in shared KNNImputer notebooks. The 9th-place author's best private score (0.493) came from a notebook they did not submit. Submitted versions scored 0.482 and 0.485. The lesson drawn: trust CV, limit tuning submissions, prefer simpler models when CV and LB decouple. [unverified, one blog; the source is a personal blog summarizing a Kaggle post] https://dongsunseng.tistory.com/entry/Child-Mind-Institute-%E2%80%94-Problematic-Internet-Use-The-Greatest-Shake-Up
- **AIMO3 (2026).** A conference deck argues the outcome was a variance problem. With 50 problems in random order and sequential time management, high-variance submissions with a high public score dominate the public board. A public high-variance notebook plus an overconfident choice produced a "big shake." Its framing is "optimizing UCB over expected mean score", meaning pick the submission with the best mean, not the lucky high. [unverified, the deck contradicts itself on whether 47/50 was achieved] https://speakerdeck.com/corochann/easy-to-guess-hard-to-verify-lessons-from-aimo-3-for-olympiad-level-ai-mathematics
- **BirdCLEF 2025.** The 2nd-place paper reports weak local-validation-to-public-LB correlation at high scores, so ranking near the top is noise. [unverified, via third-party deck, same URL as row 11]
- **Polymer 2025.** Large public/private Tg shift. Public-LB probing was called fragile by the organizers (row 10).
- **RNA 3D.** Counterexample: public and private correlated well and the top-3 order held, because the final evaluation used 20 targets and each team's two self-selected algorithms (row 9, [verified]).
- **Wrong submission selection.** One public repo reports missing a silver in CMI Detect Behavior because of a wrong submission selection. [unverified] https://awesome.ecosyste.ms/projects/github.com%2Fmert-byrktr%2Fcmi-2025

**Patterns (what the sources support; points marked "mine" are my inference, not sourced)**

1. **Final two submissions.** Sources support selecting by CV and variance, not public score (CMI, AIMO3). *Mine:* choose one best-mean candidate and one structurally different candidate (different model family or seed set), and never choose both from the same public-LB peak.
2. **Hill-climbing / stacking on OOF.** Stated directly in the NVIDIA playbook (hill climbing, stacking, pseudo-labels, multi-seed, full-data retrain) and used in rows 13-16. The playbook does not discuss the risk of overfitting CV with hundreds of candidates. *Mine:* that risk is real at 850 candidates and needs a nested or held-out check.
3. **Submission budgeting.** AIMO1 had 2 submissions per day and used four internal sets to avoid leaderboard dependence. CMI shows the failure mode: 200+ public probes by top teams. *Mine:* the harness needs a hard per-day submission governor, with most submissions reserved for decisions rather than for tuning.
4. **Threshold/metric post-processing is a risk as well as a gain.** Threshold optimization is called unstable in the CMI analysis, and fold-wise calibration gained 5.5% for polymer 3rd place. Use only on pooled OOF, and distrust it when train/test distributions differ.

## 5. Public notebooks and forums during a live competition

- **They set the field's baseline and its traps.** In AIMO3 a high-variance public notebook pulled the leaderboard (section 4). In CMI PIU a bug in shared KNNImputer notebooks hurt teams that built on them. Numina's AIMO1 writeup says its SC-TIR decoding reduced run-to-run variance compared with the public notebook's early stopping (https://huggingface.co/blog/winning-aimo-progress-prize).
- **They carry real signal when the organizers or winners feed them.** In RNA 3D the organizers shared baselines and a template-search notebook, d4t4 released training code, and Eigen released an updated training set and MSAs. All were absorbed by later entries (https://pmc.ncbi.nlm.nih.gov/articles/PMC12776560/). In the Nemotron challenge, shared notebooks and threads surfaced edge cases, debugging fixes and non-determinism warnings that winners built on (https://developer.nvidia.com/blog/lessons-from-the-leaderboard-what-5000-kagglers-taught-us-about-improving-ai-reasoning/). The BELKA organizer notes Kaggle requires winners to publish solutions and datasets (https://leashbio.substack.com/p/belka-unleashed). ARC Prize requires open-source to claim prizes (row 4).
- **How winners use them (inferred from the sources, not a documented study).** Absorb the public baseline fast, diff it against your CV, then spend effort on the lever the crowd is not pulling (private synthetic data, an external source, a different decoding strategy). Do not ensemble the public top blindly.
- **Agent-side use.** CoMind (CMU) builds in a "simulated Kaggle research community" of public kernels and discussions; Meta's AIRA3 gives agents a shared forum plus filesystem (section 8). Both treat community knowledge as an input stream.

**Design meaning:** The harness needs a "community intake" role that reads kernels and threads and tags each claim as reproduced, unreproduced, or suspected-bug, and never lets a public notebook's score set the plan.

## 6. Kaggle hackathons (judged writeups)

Hackathons are a different game. Winners are chosen by judges from a writeup, video and demo, not by a metric.

- **Gemma 4 Good (2026).** 1,600+ submissions, $200k pool. Required: a Kaggle writeup, public ~3-minute YouTube video, public repo using Gemma 4, live demo, and technical analysis. Listed weights: Impact & Vision 40%, Video Pitch & Storytelling 30%. The remaining 30% is "Technical Depth & Execution" per an unofficial third-party strategy page ([unverified]: https://barnett-reports.pages.dev/r/2026-05-09-kaggle-partner-research.html). Primary-ish sources: https://internshala.com/competitions/?p=3750 [verified as listing], https://blog.google/innovation-and-ai/technology/developers-tools/winning-entries-gemma-4-good-challenge/ [verified].
  - Winners: 1st GEM-4 (a physical assistive robot, Gemma 4 31B labels video, fine-tuned E2B drives it), 2nd Trido (voice whiteboard on budget laptops), 3rd PenguinAgent (offline wildlife dashboard). Judges praised "technical depth, engineering quality, user empathy, offline and edge design, and safety or clinical rigor." Many winners are on-device, offline, small-model builds with a human story.
- **Gemma 3n Impact Challenge (2025).** 600+ projects, 8 winners, led by accessibility tools (blind-user assistant, cognitive-support companion, pictogram translator). No official criteria in the announcement. https://blog.google/technology/developers/developers-changing-lives-with-gemma-3n/ [verified]. A third-party gist claims the video is the primary review lens and only the first two minutes of long videos are reviewed [unverified]: https://gist.github.com/bigsnarfdude/19be893b58c844cb43b2d30d07f31af0
- **MedGemma Impact Challenge.** 850+ teams, picked by a "selection committee"; winners are health tools on fine-tuned MedGemma for low-resource settings (community health workers, TB screening). No criteria published. https://blog.google/innovation-and-ai/technology/health/med-gemma-impact-challenge/ [verified]
- **OpenAI gpt-oss-20b Red-Teaming (2025).** 600+ teams, $500k. Reported criteria: severity of harm, breadth, novelty, reproducibility [unverified, one trade-press report]: https://www.infosecurity-magazine.com/news/openai-launches-red-teaming/. One participant says the standout writeup cited prior work, shipped runnable code, and showed the finding generalizing beyond the original model (https://ndurner.substack.com/p/kaggle-red-teaming-challenge-openai-gpt-oss-concluded, [verified], author opinion).

**What wins:** a real user problem with empathy, a working demo on small or edge models, a tight video, and enough engineering evidence to pass the technical check. *Mine:* this is a spec, design and storytelling job. There is no leaderboard to hill-climb, so a leaderboard-optimizing harness would be the wrong tool. The harness needs a separate "hackathon mode" with judging-rubric tracking, demo-first building, and a video/writeup checklist.

## 7. NVIDIA, March 2026: division of labor (Playground S6E3 telecom churn, AUC)

Source read in full: https://developer.nvidia.com/blog/winning-a-kaggle-competition-with-generative-ai-assisted-coding/ [verified]. It is one author's overview, not a controlled study.

- **Result:** 1st place. 4-level stack of 150 models selected from 850 experiments. 600,000+ lines of LLM-written code. Author Chris Deotte, a 4x Kaggle grandmaster at NVIDIA.
- **Agents:** GPT-5.4 Pro, Gemini 3.1 Pro, Claude Opus 4.6. The post does not say which agent did what.
- **Human (strategy and selection):** set the workflow (EDA, then baselines, then feature engineering, then combining), wrote the prompts, and chose which ideas to pursue. Ideas came from the human, from papers and forums, from EDA findings, or from joint brainstorming with the LLM. In chat-window setups the human ran the code and pasted results back.
- **Agents (code and execution):** wrote EDA code, baselines, feature variants, merging, distillation and stacking code. CLI agents such as Claude Code ran their own code and aggregated results across files.
- **Experiment protocol:** every experiment, successful or not, wrote OOF and test predictions to disk as NumPy files named by model and version. Baselines were deliberately diverse (GBDT, NN, others). Speed came from GPU libraries (cuDF, cuML, XGBoost, PyTorch).
- **Stated bottlenecks:** writing code and running it. LLMs address the first, GPUs the second.
- **Not stated:** how 150 were chosen from 850, GPU count, fold/seed counts, cost, how stacking overfit was controlled, failed approaches, or each agent's measured contribution.
- **Design meaning:** The only fully documented AI-assisted win keeps the human as strategist and idea selector. It confirms the OOF-artifact convention and a fixed playbook. It does not demonstrate unattended operation, and it ran on NVIDIA's GPUs, not Kaggle kernels.

## 8. AI agents or agent-assisted solos in live competitions

| Case | Claim | Status |
|---|---|---|
| Meta AIRA3 | 8th of ~4,000 teams, gold, in a live NVIDIA-run competition to fine-tune a 30B Nemotron model (entered June 2026). Many long-running agents (model plus coding harness pairs) coordinate through a shared forum and shared filesystem, with no central planner. The scored entry was an ensemble of GPT 5.5 in OpenCode and Claude 4.8 in Claude Code. Gold-level rank in about 2-3 days for that pairing, 6-7 days for others. Meta calls it the first gold by an autonomous agent in a live competition. | [unverified] Meta announcement thread, relayed by https://threadreaderapp.com/thread/2096271545589190927.html and https://explainx.ai/blog/meta-aira3-gold-medal-nvidia-kaggle-nemotron-2026 (the explainx piece says the claim is not independently audited). No human-involvement detail is given. I infer this is the same competition as row 8, but that is not stated. |
| CoMind (CMU) | Eight live Kaggle competitions; on average beat 92.6% of human competitors; top 5% on three leaderboards, top 1% on one. Multi-agent, parallel exploration, simulated community knowledge. | [verified, abstract only] https://arxiv.org/abs/2506.20640 . Not top-10 and not top-3. |
| Agent K v1.0 | 6 gold, 3 silver, 7 bronze equivalents, top 38% overall. A 4x grandmaster calls "grandmaster-level" claims unqualified BS. | [unverified] https://arxiv.org/abs/2411.03562 ; critique https://analyticsindiamag.com/ai-insights-analysis/kaggle-grandmaster-level-agents-are-total-unqualified-bs/ |
| HSE team, 2026 NeuroGolf | Gold reportedly via 330 ChatGPT-based agents. Not identified as a Kaggle placement top-10. | [unverified] https://quantumzeitgeist.com/kaggle-agents-solved-puzzles-winning/ |
| Deotte, Playground S6E3 | Human-in-the-loop 1st place (section 7). | [verified] |
| CMI Detect Behavior | Forum hearsay that 1st used LLM agents. | [unverified] https://smbcommunity.lenovo.com/ai/post/is-anyone-currently-working-on-kaggle-competitions-IgWQVLZ4zFxfYz2 |

**Bottom line:** I found no verified case of a fully autonomous agent placing top-10 on a live Kaggle leaderboard. The strongest claim (AIRA3) is Meta's own, with details missing. The verified AI-assisted win is human-steered. Gold-level results (AIRA3) came from multi-agent exploration with shared memory, not a single long agent, and from a competition with a fixed starting model and a verifiable data-generation lever.

## Implications for Kaggle-harness (ranked)

1. **Objective and validation integrity.** This is the drift problem. The harness should pin the metric, the competition rules, and a trusted CV protocol in a durable, non-compactable spec. Every experiment must be scored against it, and any change to CV needs explicit sign-off. Shake-up cases (CMI, AIMO3, polymer) were lost on validation and selection, not on ideas.
2. **Submission and final-selection governor.** Hard per-day budget, a reserved-for-decisions quota, a rule that final-2 selection uses CV mean and variance (not public score), and one deliberately different second pick. Log every submission with its reason.
3. **Standardized high-throughput experiment loop on Kaggle kernels.** OOF plus test prediction artifacts for every experiment, with a naming scheme, in a ledger that the whole run reads. This feeds the ensemble layer and survives context resets. Schedule kernels around quotas and across 2-3 competitions.
4. **Mechanical ensemble engine.** Hill climbing, ridge/logistic stacking, rank blending and multi-seed or full-data refit on the OOF ledger, with a nested or held-out check against stacking overfit. Cheap, high-yield for tabular, no new ideas required.
5. **Pipeline-level idea search with a verification gate.** For LLM, science and reasoning competitions, the decider was a data lever: synthetic or distilled data with verified traces, external data, pseudo-labeling, test-time methods. Make "what is the data lever" an explicit early research step, run before any model tuning.
6. **Skeptical community intake.** A reader role for public notebooks, discussions and past winners that tags claims as reproduced, unreproduced, or suspected bug, and never lets a public score set direction. Include leak and distribution-shift checks (train vs test missingness, public vs private shift).
7. **Human-in-the-loop checkpoints at strategy points.** The one fully documented AI-assisted win was human-steered. Agents have shown novelty without converting it to performance. Let the user approve direction changes and final picks, and let agents run everything between them unattended. Keep a clean role split: strategist context separate from coder context, so coding noise does not push out the objective.
8. **Multi-agent parallelism with shared memory (later).** AIRA3 suggests a shared forum plus filesystem outperforms a single long agent, but the evidence is unverified. Our constraint is Claude only, so this is pluralism of Claude instances, not model diversity.
9. **Hackathon mode.** A separate workflow: rubric extraction, demo-first build, small or edge model use, 3-minute video script, writeup checklist, and an honest check that the demo is real.

**Things I could not verify:** any winner's own Kaggle writeup text; AIMO3 winner and score; AIRA3's human involvement and exact competition identity; hackathon official rubrics; the full 25-30 row target.
