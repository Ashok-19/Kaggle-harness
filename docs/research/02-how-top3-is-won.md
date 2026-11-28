# 02 - What actually decides 1st-3rd place (2024-2026), v2

Rewritten 2026-11-28. Tags: **[verified]** = read through the Kaggle CLI (`kaggle competitions topics show <id>`, `kaggle competitions pages <comp> list <comp> --content`). **[unverified]** = anything else (web pages, blogs, my inference). Citations as `T<id>` mean `kaggle competitions topics show <id>`.

## 0. What changed versus v1

- v1 could not read Kaggle pages. Now the CLI returns the full text of winners' own posts. This table has 41 labelled competitions plus AIMO3 (announcements only), against 17 rows from secondary sources.
- **Corrections to v1 [verified]:** (a) Playground S5E2 was won by a *single* XGBoost with 500 features on one A100; a 138-feature version on one Kaggle T4 "also wins first place" (T565539). (b) The only fully documented AI-assisted tabular win (S6E3) used **4x A100** and 850 models (T686686), so it does not fit Kaggle quota. (c) v1 found no leak and no primary CV-design win. Now: LEAP had leak-based solutions and the host asked for their disqualification (T519249, title only); AES2 and ISIC 1st places were CV-design led. (d) v1 said no top-10 agent result was verified. Now four podium wins state that coding agents wrote most of the code (section 6).
- v1 claims not re-read stay marked [unverified] (web-read earlier): ARC 2024 ARChitects, Stanford RNA 3D hybrid-vs-TBM numbers, Polymer 2025, CMI-PIU shake-up numbers, hackathon sections.

## 1. Table

Labels: DI data insight/leak; CV; ENS ensemble/compute scale; EXT external data/pretrained; PL pseudo-label/distill/synthetic data; PP post-processing/metric; ARCH novel architecture/formulation; PAPER research idea from a paper (a specific published method adopted as the lever); OTH other. Quota fit: Y fits ~30 GPU-h/week on T4x2, P partly (inference or a small variant fits), N no. "Places" = which of 1-3 I read. Everything below is [verified] from the cited topic ids; "ns" = compute not stated.

| # | Competition (end), domain | Places, ids | Deciding margin | Research / literature ideas used | Compute | Quota |
|---|---|---|---|---|---|---|
| 1 | AIMO1 (Jun 2024), LLM math | 1,2,3: 519303, 518964, 517206 | PAPER+EXT | 1st: MuMath-Code 2-stage recipe (CoT then tool-integrated reasoning, TIR), ToRA-style GPT-4 TIR data, SC-TIR decoding, 4 internal val sets. 2nd: outcome reward model for weighted voting, model-weight interpolation for diverse samples. 3rd: untuned DeepSeekMath-RL, FP16 KV cache, penalize answers that appear in the problem text | 1st: 8xH100, 10 h; inference on T4 | train N, infer Y |
| 2 | AIMO2 (Apr 2025), LLM math | 1,2,3: 574765, 572948, 573314 | PL | 1st: 2.2M R1 CoT solutions of 540K AoPS problems into Qwen2.5-14B, small TIR set, mergekit CoT/TIR merge, TensorRT-LLM FP8, ReDrafter speculative decoding. 2nd: SFT then DPO to cut length (Light-R1 code), W4KV8 quantization. 3rd: no training, dynamic early stop across branches | 2nd: 8xA800, 11 h SFT + 40 h DPO; infer 4xL4 | N |
| 3 | AIMO3 (Apr 2026), LLM math | announcements only: 714435, 708484, 702188 | not read | Host: the main competition "ended up being dominated by one notebook" built around gpt-oss-120b. Top-5 named. Math Corpus Prize went to CrystalMath (filter pipeline for hard-problem correctness) | H100 at rerun | not rated |
| 4 | LMSYS Arena (Aug 2024), NLP | 1,2,3: 527629, 527685, 527766 | PL | 1st: Llama3-70B and Qwen2-72B teachers in 5 folds, logit distillation into Gemma2-9B. 2nd: full-parameter BF16 with Kahan summation, 240k pseudo labels, LLM-judge prompt format (arXiv 2306.05685). 3rd: 500k pseudo labels, disable Gemma2 softcapping (+0.002 CV) | 2nd: 4xA100 last 10 days; infer T4x2 | train N, infer Y |
| 5 | Eedi misconceptions (Dec 2024), NLP | 1,3: 551688, 551498 | PL+EXT; 3rd DI | 1st: Claude 3.5 Sonnet CoT distillation, 4k+ synthetic misconceptions merged with dedup, retrieve-rerank Qwen. 3rd: found 900+ misconceptions never in train that the test set uses ("magic boost") | ns | P |
| 6 | NVIDIA Nemotron reasoning (Jun 2026), LLM fine-tune | 1: 709231 | PL | Synthetic problems with solver-written, verified traces. Decide what the model memorizes vs computes in-trace (HEX compression, DFS for cryptarithms). LoRA rank <= 32 on a 30B model | ns | N |
| 7 | ARC Prize 2025, reasoning | 1: 651671 | PL; PAPER secondary | 4-stage synthetic puzzle pipeline (gpt-oss-120b, 266k mixed summaries, 3.2M augmented samples), ARChitects-style test-time training, Tiny Recursive Model (TRM) ensembled with Qwen3 | Generation 8xH100 at 15k tok/s; TRM 24 h 8xH100 | N |
| 8 | BirdCLEF+ 2025, audio | 1,2: 583577, 583699 | PL | Multi-iteration noisy student with MixUp on unlabeled soundscapes, power transform on pseudo-labels, separate Amphibia/Insecta models, pretrained backbones carried over from 2024 | ns; CPU infer | P |
| 9 | BirdCLEF 2026, audio | 1,2: 704752, 704399 | PL (distill) | 1st: cosine embedding distillation from Perch v2 plus noisy student; 2nd: diverse ensemble, taxon specialist, public Perch/SED notebooks. 1st used Claude Code as a software agent, human as "DS agent" | ns; CPU infer | P |
| 10 | CMI Detect Behavior (Sep 2025), sensor TS | 1,2: 603611, 603594 | PP | 1st: ensembles of IMU-only and all-sensor models, per-subject class/orientation balancing post-processing. 2nd: "dataset trick" post-processing (0.858 to big jump), online pseudo-labeling by one-step test-time updates | ns | Y |
| 11 | CMI Problematic Internet Use (Dec 2024), tabular | 1,2: 552638, 552712 | DI | 1st: predict PCIAT-total, then map to labels; 5-model GBDT vote; author says luck mattered. 2nd: hand-written missing-value rules | CPU GBDT | Y |
| 12 | HMS EEG (Apr 2024), signal | 1,2,3: 492560, 492254, 492471 | ENS; 2nd ARCH, 3rd CV | 1st: 4-person diverse ensemble on a shared validation. 2nd: 3D-CNN (x3d-l) on 16-channel STFT. 3rd: patient-split CV, validate only on rows with >=10 votes, GPU melspec | ns | P |
| 13 | ISIC 2024 | 1,2: 533196, 532704 | CV | 1st: 5-fold StratifiedGroup run 10 seeds (Mercedes trick), patient-relative features (z-score within patient), GBDT+EVA02/EdgeNeXt image features. 2nd: 54 GBDTs, TIP tabular-image pretraining paper | ns | Y |
| 14 | LEAP climate (Jul 2024) | 1,2: 523063, 523055 | ARCH; 2nd EXT | 1st: auxiliary loss, TPU, best single models, non-leak. 2nd: use the whole low-resolution dataset, diff loss, feature-group fine-tuning (from VPP 2021), hill climbing | 1st: >$200 Colab TPU | N |
| 15 | AES 2.0 (Jul 2024), NLP | 1,2: 516791, 516582 | CV | 1st: analysis of old vs new data scoring patterns to get a CV-LB match, DeBERTa, two pseudo-label rounds, tuned thresholds. 2nd: pretrain on Persuade then Kaggle-only | ns | P |
| 16 | BELKA (Jul 2024), chemistry | 1: 519020 | EXT | From-scratch 4-layer transformer, BERT-style MLM plus SMILES-to-ECFP pretraining, external data with masked loss | A100 Colab | P |
| 17 | Optiver (Mar 2024), finance | 1: 487446 | DI | ~300 "magic" features, CatBoost+GRU+Transformer, online learning during inference (5 refits), post-processing; holdout = last 81 days | ns | P |
| 18 | Playground S5E2 (Feb 2025), tabular | 1,3: 565539, 565653 | DI at throughput | Many feature ideas tested with cuDF; single model; original-dataset stats | 1xA100; T4 variant also wins | Y |
| 19 | Playground S6E3 (Mar 2026) | 1,3: 686686, 686834 | ENS | 1st: KGMON playbook, 4-level stack, 850 models, 600k lines written by GPT-5.4/Gemini 3.1/Opus 4.6. 3rd: 100 OOFs incl. public kernels, laptop RTX 4060 | 1st: 4xA100 | 1st N, 3rd Y |
| 20 | Playground S4E10 (Oct 2024) | 1,2: 543725, 543766 | ENS | Numeric features also as categorical, Optuna x10 per GBDT, original dataset; 2nd: 21-24 models | ns | Y |
| 21 | MAP math misconceptions (Oct 2025), NLP | 1,2,3: 612268, 612145, 612059 | ARCH | 1st: suffix-classification head over candidates with FlexAttention prefix sharing, offload_adam for up-to-32B on one A100. 2nd: LLM-generated data for rare labels. 3rd: R-Drop, answer-choice hints, Qwen3-14B | 1st: one A100 80G | P |
| 22 | Jigsaw rules (Oct 2025), NLP | 1,3: 613305, 613324 | ARCH (test-time training) | Fine-tune LLMs online on the test file's own labeled examples, validated on public LB (host said random split). 3rd: pretrain LoRA then TTT in a 12 h window, embeddings into GBDT | 2xT4 in-kernel | Y |
| 23 | Konwinski (Mar 2025), code agents | 1: 568884 | PAPER | Agentless 1.5 adapted to Qwen2.5-Coder-32B, search/replace diffs, regression tests, time manager | RTX 4090, 5-7 h run | P |
| 24 | CSIRO biomass (Jan 2026), CV | 1: 670735 | EXT | DINOv3-Huge backbone, state+date folds, two rounds of pseudo-labels (semi-supervised variants failed) | ns | P |
| 25 | Waveform inversion (Jun 2025), science | 1,2,3: 587388, 587950, 587419 | ARCH; 2nd PAPER | 1st: reshape seismic channels into an image, EVA02 ViT without U-Net, iterative pseudo-labels. 2nd: classical full-waveform inversion refinement, 28.8 to 7.6. 3rd: forward-model synthetic data | 3rd: 4xA100, 5.5 days, 13 TB | N |
| 26 | Santa 2023, optimization | 1: 472405 | OTH | Cluster decomposition of pieces, short commutator move sequences | CPU | Y |
| 27 | Santa 2024 | 2: 560533 (1st = repo link only, 560560) | PAPER | Iterated local search with restricted k-opt plus kick (TSP literature) | CPU | Y |
| 28 | Santa 2025 | 1,3: 672465, 671181 | ENS | 1st: genetic algorithm, GPU relaxation, symmetry, AI-assisted literature search. 3rd: customized Sparrow, Rust, C++ annealing | 1st: ~1000 h RTX 5090, $250 | N |
| 29 | Orbit Wars (Jul 2026), simulation | 1,2: 724268, 723728 | ENS | 1st: 200M-param transformer, PPO, 15B self-play steps, Rust rewrite of the env, all code by Codex. 2nd: 4.3M params, 10B steps | 8 GPUs | N |
| 30 | NeuroGolf (Jul 2026), program synthesis | 1: 726654, 726883 | ENS (agent throughput) | 4 humans plus ChatGPT/Codex/Claude Code; "architectural rewrites" +0.5 per task vs +0.05 for tweaking; genetic search over agent prompts | LLM tokens | P |
| 31 | RSNA lumbar (Oct 2024) | 1,2,3: 540091, 539452, 539453 | ARCH | Two-stage: localize levels/coordinates (public coordinate dataset), then crop-and-classify | 1st: Colab T4 | Y |
| 32 | RSNA aneurysm (Oct 2025) | 1,2,3: 611846, 611867, 611856 | ARCH | 1st: coarse-to-fine nnU-Net vessel mask, 3D ROI classifier, ablation table. 2nd: multitask nnU-Net, arXiv paper | train 4090; infer 2xT4 | P |
| 33 | UM MCTS (Dec 2024), tabular | 1,3: 549801, 549588 | DI | 1st: run the organizer's own tree search for seconds on each game to build features. 3rd: agent-swap flip augmentation | ns | Y |
| 34 | CAFA 6 (Jun 2026), biology | 1,2,3: 709383, 711635, 709281 | ENS | 1st: lab's long line of published methods (GOLabeler, NetGO, DeepGraphGO) ensembled. 2nd: py-boost GBDT, GCN, literature data, CAFA5 rollback. 3rd: ESM2 + ProtT5 embeddings | 2nd: V100, 2 h/fold | P |
| 35 | Deep Past translation (Mar 2026) | 2: 684345 | EXT | ByT5-large, LLM-aligned sentences, 60 OCR'd papers (60k pairs) | ns | P |
| 36 | Rogii wellbore (Aug 2026) | 1,2: 733220, 733432 | ARCH | 1st: 2D alignment with cross-entropy, particle filter, simulation pretraining, code by Codex. 2nd: anchor-grid CNN with DP decoding on synthetic data, Claude Code | ns | P |
| 37 | Stanford RNA 3D (Sep 2025) | 1: 609774 | EXT | No GPUs: template-based modeling, DRfold2, Boltz-1 | CPU | Y |
| 38 | Google Code Golf (Oct 2025) | 1,2: 614092, 618673 | OTH | 5 expert golfers, hours per task, zlib; 2nd: character-level fuzzer | CPU | Y |
| 39 | LLM Prompt Recovery (Apr 2024) | 1,2,3: 494343, 494497, 494621 | PP | 1st: append a token string that exploits the sentence-T5 metric (HF vs TF tokenization of `</s>`). 2nd: brute-force mean-prompt tokens | ns | Y |
| 40 | Vesuvius surface (Feb 2026) | 1: 679238 | PP | nnU-Net ensemble (4000 epochs), Euler-number-style topology post-processing, ChatGPT helped fit 4 models | 2xT4 infer | P |
| 41 | PhysioNet ECG (Jan 2026) | 1,2: 669584, 669871 | DI | 1st: image rectification, Fourier-domain resampling. 2nd: swap in original PTB-XL signals, sparse-mask sampling | ns | P |
| 42 | MABe (Dec 2025) | 2: 663083 | DI | Fix 25 fps lab, manually fixed ID swaps, per-lab action thresholds | ns | Y |

Not read and still gaps: Jane Street, BELKA 2nd/3rd, ARC 2024 podium, Polymer (top topics rate-limited or absent). No writeup text was found for AIMO3 winners.

## 2. Tally (primary label, 41 rows; AIMO3 excluded) [verified, my labelling]

| Category | n | Share |
|---|---|---|
| ARCH (novel architecture/formulation) | 7 | 17% |
| PL (pseudo-label/distill/synthetic) | 7 | 17% |
| ENS (ensemble/compute/throughput) | 7 | 17% |
| DI (data insight/leak) | 6 | 15% |
| EXT (external data/pretrained) | 4 | 10% |
| PAPER (research idea from a paper) | 3 | 7% |
| PP (post-processing/metric) | 3 | 7% |
| CV design | 2 | 5% |
| OTH | 2 | 5% |

Secondary margins appear far more often: CV discipline in about a dozen writeups, PL or distillation in about a dozen, ensembling in more than half. The primary label is a judgment call and the split between ARCH, PL and PAPER is soft.

Reading:
- **Leaks:** one competition (LEAP) had leak exploitation, and its winners were non-leak (T523063). Leaks are rare at the top now. Metric exploits are not: Prompt Recovery was won by a tokenizer-mismatch trick, CMI Detect 2nd by a post-processing "dataset trick".
- **PL + EXT + ARCH + PAPER = 21/41 (51%)** are "idea" wins. ENS + DI (13/41) are mostly throughput-driven, but DI wins also come from reading the data and rules closely (UM MCTS, Eedi 3rd, AES2).

## 3. Idea search or throughput, by domain

- **Tabular and Playground (rows 11, 17-20, 33):** throughput plus data insight. The features and stack topology are standard. S5E2 and S6E3 show the gap: one A100 or 4xA100 experiment volume, but a T4 variant still won S5E2. Throughput wins here, but within Kaggle's quota it is mostly about ranking experiments cheaply, not buying GPUs.
- **LLM, reasoning, NLP (rows 1-7, 21-22):** idea search wins. The lever is almost always a data pipeline (distill, synthetic, verified traces) or a formulation (suffix classification, test-time training). Throughput then executes it. Heavy training compute was spent off-Kaggle (8xH100, A800, 4xA100) so a quota-limited harness cannot reproduce the winner, but it can reproduce inference-side levers (SC-TIR, early stopping, TTT inside a 12 h kernel, T4x2 inference).
- **Audio, CV, medical (rows 8-9, 12-13, 24, 31-32, 40):** a mix. Pretrained backbones plus pseudo-labeling iterations (more throughput) and pipeline design (idea). Ablations are rare and shallow.
- **Science and simulation (rows 14, 25, 34-37, 41):** domain idea or domain data. Physics (FWI), templates (TBM), forward-modeled synthetic data, ten years of lab papers. Hard to automate without a literature step.
- **Optimization (rows 26-28, 38):** algorithm choice plus compute. Santa 2025 1st spent ~1000 GPU-hours; Santa 2023/2024 were CPU and algorithm design.
- **RL and agents (rows 29-30):** compute scale (15B steps; agent teams) and engineering of the loop (Rust env, evolving prompts).

**Answer:** idea search sets the ceiling in LLM, science, and puzzle domains; throughput sets the ranking in tabular and RL. In both, the winners' ideas are cheap to state and expensive to verify, so the harness's real bottleneck is *verified experiment throughput on a small GPU budget*.

## 4. How often did winners use ideas from recent papers?

- **Explicitly cited or named a paper-level method in a podium post I read: about 14 of 42 competitions** [verified, my count]: MuMath-Code, ToRA, Light-R1, ReDrafter, LLM-as-judge format (2306.05685), TIP, R-Drop, Agentless, TRM, Sparrow, GOLabeler/NetGO/DeepGraphGO, BERT-style MLM, Perch v2/AudioProtoPNet, nnU-Net, DINOv3.
- **As the deciding lever: 3 rows (7%)**, plus secondary in several. Most borrowed methods are 1-4 years old (2021-2025), already packaged as code (nnU-Net, TRL, vLLM, Light-R1, mergekit, DINOv3 weights). Winners adopt *released code and checkpoints*, not paper-only ideas.
- **Public notebooks are the main transfer path.** Numina credits a public notebook for the TIR pivot (T519303); BirdCLEF 2026 1st and 2nd both built on public Perch/SED notebooks and on previous-year winners (T704752, T704399); Eedi 3rd used a public retriever (T551498); RSNA 1st-3rd all credit the same public coordinate dataset and baselines.
- **Prior winners are read as literature:** BirdCLEF 2025 and 2026 posts cite 2024 and 2025 winners; CAFA 6 2nd explicitly built on its own CAFA 5 solution (T711635); Santa 2025 1st used AI for literature search (T672465).

## 5. What a winning research workflow looks like [verified, synthesized]

1. **Rules, metric, and data forensics first.** AES2 1st found old vs new data with different score patterns and rebuilt CV around it (T516791); Eedi 3rd found unseen test misconceptions (T551498); UM MCTS 1st read the organizer's tooling (T549801); Prompt Recovery 1st found the metric's tokenizer mismatch (T494343); BELKA and Optiver winners fixed validation up front (T487446).
2. **Validation is chosen by the shift structure,** not by default: group-by-patient (HMS, ISIC), state+date (CSIRO), last 81 days (Optiver), 4 internal sets (AIMO1). Two winners validated on the public LB deliberately because the host said the split was random (Jigsaw, T613305) and one said "trust CV (and LB a bit)" (T516791). The rule is: *justify the validator with the split design, then freeze it.*
3. **Start from a public baseline, diff it, then pull a lever the crowd is not pulling** (T519303, T704399).
4. **Ablate cheaply, adopt only gains that survive two tests.** Examples: Waveform 1st recorded CV 46.9 to 32 from one reshape and discarded larger EVA backbones that overfit (T587388); RSNA aneurysm 1st published an ablation table (T611846); AIMO2 2nd compared against AIME 2025 plus a reference set (T572948). Many winners say they did not ablate rigorously (Orbit Wars 2nd, T723728), and several mention public-LB gains that did not carry to private ([unverified, v1]: Polymer, BirdCLEF 2025).
5. **Failed ideas are recorded and transfer:** semi-supervised variants failed vs pseudo-labels (CSIRO), Gemma2-27B never trained properly (LMSYS 3rd), MMOS data capped at 16/50 (Numina). The harness should keep a negative-results log.
6. **Scale the winning loop late.** Noisy-student iterations (BirdCLEF), 850 stack models (S6E3), 4000-epoch nnU-Net (Vesuvius) were run after the recipe was fixed.
7. **Human + agent split:** BirdCLEF 2026 1st: "agents are excellent at software development but weaker at DS/ML when it comes to novelty" (T704752). Deotte's NeuroGolf post: agents were mentored by humans in 4-hour campaigns, then the best-context agent became manager (T726883).

## 6. Agent-written and agent-led results (replaces v1 sections 7-8 where verified)

| Case | What is verified | Source |
|---|---|---|
| Playground S6E3 1st | LLM agents wrote 600k lines, 850 models on 4xA100, human playbook | T686686 |
| NeuroGolf 1st (Jul 2026) | 5-person team ("Team Kaggle Agent") plus ChatGPT/Codex/Claude Code; humans mentored agents | T726654, T726883 |
| Rogii 1st | "Most of the code was written with Codex"; 2nd: "partner Claude Code Agent" | T733220, T733432 |
| Orbit Wars 1st | All code by Codex (author wrote none), 15B-step RL | T724268 |
| BirdCLEF 2026 | 1st used Claude Code for software; a fully automated "autoresearcher" solver with email approval gates reached 101st and is titled as removed from the competition (reason not stated) | T704752, T704391 |

[unverified, v1 web sources kept]: Meta AIRA3 (gold, 8th/~4,000), CoMind (top 5% on three boards), Agent K v1.0, HSE "330 agents". **Bottom line:** no verified *fully unattended* top-3. Humans steered every verified win. Agent-heavy podium wins are now routine in 2026, so the competition field itself is AI-accelerated.

## 7. Endgame and shake-up patterns (kept from v1)

- [unverified, v1] CMI-PIU top-10 averaged 212 public vs 64 private submissions; AIMO3 shake-up read as a variance problem; Polymer public/private Tg shift.
- [verified] CMI-PIU 1st calls the win luck (T552638); S4E10 2nd did not pick their best-LB submission (T543766); CMI Detect 2nd's late post-processing jump shows one trick can rewrite the board (T603594); AIMO3 main board was dominated by one shared notebook (T708484).
- Patterns (mine): pick one best-mean and one structurally different final submission; track a submission budget; distrust threshold tuning when distributions differ; prefer validation matched to the split design.

## 8. Hackathons [unverified, from v1]

Judged writeups (Gemma 4 Good, Gemma 3n, MedGemma, gpt-oss red-teaming) are won on user-problem fit, on-device demos and video, not a leaderboard. They need a separate rubric-driven mode.

## Implications for Kaggle-harness

1. **Design for verified experiment throughput within quota, not for GPU scale.** Many wins that fit the quota are available (Table "Y"/"P": CMI, ISIC, Jigsaw TTT, RSNA lumbar, RNA templates, Prompt Recovery, UM MCTS). Prioritize competitions where inference-side and tabular levers decide. Treat LLM-fine-tune and large-RL competitions as low-odds unless the lever is test-time.
2. **Per-competition limits record.** Read Code Requirements, hardware pool, internet, and file format at start (see 05 section "Code-competition limits"). Limits differ widely (AIMO3 GPU 5 h, BirdCLEF CPU 90 min).
3. **Early forensic step before modeling:** metric implementation, train/test shift, old-vs-new data, unseen labels, host tooling (T516791, T551498, T549801, T494343). This produced the decisive margin in about 6 rows.
4. **Frozen validator with a written justification** from the split design, and a submission/selection governor (v1 items 1-2 stand).
5. **Idea-search loop with a negative-results ledger:** hypotheses tied to a specific lever from the priors library, each tested on a small ablation budget, recorded as kept/failed.
6. **Literature step = released code, not papers.** Search prior-year winners, public notebooks, and model hubs for ready implementations of the lever. Pull checkpoints into datasets before the internet-off rerun.
7. **Agent role split:** a "software" role (writes and runs code, cheap) and a "DS" role (hypotheses, validation, selection) with human approval at direction changes and final picks; verified wins keep humans in the loop (T704752, T726883).
8. **Compliance:** keep the human submit gate; AIMO3-style rules can restrict runtime LLMs to open weights and require publishing; private sharing outside a team is banned, so cross-competition memory must not leak competition data.
9. Hackathon mode as in v1.

### Priors library: recurring winning techniques by domain

- **Tabular:** original/external dataset appended; numeric also as categorical; target reframing (CMI-PIU PCIAT-total, S5E4 residual/ratio [unverified]); repeated-seed grouped CV; GBDT+NN diversity; hill climbing/Ridge stacking over OOF; nested-fold target encoding; feature search at GPU speed; pseudo-labeling with filtering; relative-to-group features (ISIC patient z-score); test-time online updating (Optiver).
- **LLM and reasoning:** distill from the strongest teacher with answer verification; synthetic problems with solver-written traces; TIR with majority/weighted voting; early-stop and speculative decoding for time budget; quantization (FP8, AWQ, W4KV8) for T4/L4; DPO or merging to shorten outputs; test-time training on test examples; prefix-sharing classification head instead of generation; R-Drop for noisy labels; open-weight teachers only when rules demand.
- **Audio/CV/medical:** pretrained backbones (DINOv3, EVA02, Perch v2); multi-iteration noisy-student with soft labels and power transform; embedding distillation from a larger model; coarse-to-fine localization then classify (nnU-Net); two-stage coordinates then severity; overlap/TTA smoothing; topological post-processing; taxon specialists.
- **Time series/sensors:** per-lab/subject normalization and balancing post-processing; handcrafted IMU diffs plus CNN-GRU; per-class thresholds on pooled OOF; frame-rate and ID-swap cleaning.
- **Science:** classical physics as refinement (FWI), forward-modeled synthetic data, template-based modeling, lab-literature ensembles, pretraining on synthetic labels.
- **Optimization and puzzles:** iterated local search with k-opt and kicks; genetic algorithm plus relaxation and symmetry; translating public SA code to C++/Rust; hand-written verifiers; GPU parallel relaxation.
- **RL and agents:** simulator rewrite in Rust or C++, PPO self-play at scale, small action spaces, parity tests against replays; multi-agent prompt evolution with human mentorship.
- **Metrics:** inspect the metric code for tokenizer/format quirks (Prompt Recovery); use pooled OOF thresholds; avoid public-LB-only tuning unless the split is random.

**Not verified:** AIMO3 winner write-ups; BELKA 2nd/3rd; compute for many tabular and CV winners (not stated); why BirdCLEF 2026's Claude Code solver was removed; AIRA3 and other v1 agent claims.
