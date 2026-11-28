# Quantum onboarding: Google "Verifiable Quantum Circuit Compilation"

Kaggle ref `google-verifiable-quantum-circuit-compilation`. Researched 2026-11-28 with the Kaggle CLI (pages, files, metric notebook, starter notebook, leaderboard) and the verifier sources in the competition data. The first `exact_objective` competition.

## The competition in one paragraph

This is a **file-submission** competition, not a code competition. You upload a zip of kickmix circuit files for three independent benchmarks. Kaggle's metric simulates every circuit on many seeded inputs with the competition's own verifiers. If any benchmark fails verification, the whole submission errors (no partial credit). Otherwise:

```
score = ( prod_b  cost_b_ref / cost_b ) ^ (1/3)        higher is better; the sample submission scores 1.0
```

Each benchmark's reference cost is measured on the sample submission under the same secret salt as yours, one salt per leaderboard split. Scoring takes about 45 minutes per submission.

## Benchmarks

The verifiers in `verifiers/` define each contract; the paper (arXiv 2610.23832, shipped as `verifiable_circuit_compilation.pdf`) explains them. Every task fails on any wrong shot: inputs must be restored, scratch qubits must return to |0>, and the phase must be right. Measurement-based uncomputation (`HMR`, `R`) is allowed. The `HMR`/`R` outcomes and the test inputs are seeded from SHA-256(canonical .kmb bytes) + salt, so any edit gets fresh tests.

### invsqrt (Benchmark I, fusion stopping power)
- Contract: |x>|0> -> e^{2πi/√x}|x>|0> for every x in [1, 3,133,452]. One register, `x`, of 22 qubits (little endian). It must be restored, and all other qubits are scratch.
- Accuracy: phase within `2^-24/√x` turns, compared in 64-bit fixed point.
- Shots: every x is run 64 times, which is 200,540,928 shots.
- Cost: `Q × C`, where Q = `circuit.num_qubits` and C = mean Toffoli-like gates per shot (CCX, CCZ, CSWAP) + T/4.
  - `Z_POW` rotations are priced in T gates: Clifford angles are free, T angles cost 1, and other angles cost `0.56·log2(1/ε) + 5.3`.
  - ε is the largest synthesis error that fits the unused tolerance: `n_rot · 2ε ≤ 2π · min_margin`. Using the tolerance therefore makes the rotations more expensive.
- Reference: 260 qubits, 7,735 Toffolis, 1 T, 37 rotations. **Cost 2,076,774.233715282**. It has no randomness, so it is the same under every salt; measured under the harness salt and another salt.
- Runtime: 151 s for full verification on 16 local cores; **842 s on Kaggle's 4 cores**; 4 s in smoke.

### dqi (Benchmark II, Decoded Quantum Interferometry)
- Contract: a reversible syndrome decoder for RS(4095, 4025) over GF(2^12).
  - Registers: `S0..S69` (12 qubits each, the syndromes, which must be restored) and `E0..E4094` (12 classical bits each, the MBUC record M). No other registers are allowed.
  - It must apply the phase `(-1)^{Σ popcount(e_j ∧ M_j)}`, return all ancillas to 0, and use no `Z_POW`.
- Shots: 102,400 (400 batches of 256). Each shot draws an error weight k ≤ 35 from the DQI eigenvector distribution, then k positions and values, then a uniform M.
- **Failures are allowed but priced.** With k failed shots out of N, `ε₊` is the one-sided Clopper–Pearson upper bound at confidence 1 − 2^-128.
  - It must satisfy `ε₊ < 1/16`.
  - Cost: `R(ε₊) · Q² · T`, with `R(ε) = ln2 / −ln(½ + 2√ε)` and T = mean Toffoli-like gates per shot.
  - At 0 failures in 102,400 shots, ε₊ = 1 − 2^(−128/102400) ≈ 8.66e-4, which gives R ≈ 1.19. With fewer than about 1,400 shots even a perfect decoder fails the 1/16 bar, which matters for smoke checks.
- Reference: `sample_submission/dqi.kmb` is **886 MB** and compresses to ~120 MB.
  - 1,893 qubits, 5,725,111.5 mean Toffolis, 0 failures in 102,400 shots, ε₊ = 8.66e-4, R = 1.19126.
  - **Cost 24,439,477,001,569.883** (2.444e13) under the harness salt, measured on Kaggle.
  - The public frontier's ~3.05e11 is a ratio of about 80.
- Runtime on Kaggle (4 cores): 235 s full, 27 s smoke.
- Memory: the dqi verifier forks 4 workers. Its docstring says each needs about 6 GB for the reference decoder, which fits Kaggle's 4-core / 30 GB CPU kernels but not this 15 GB desktop.
- Not run locally.

### dfthcsos (Benchmark III, FeMoCo block encoding)
- The submission is `dfthcsos/angle_k_0..angle_k_{K-1}` (.kmb/.kmx, numbered from 0 with no gaps) plus `submission.npz`:
  - the factorization `U (R,B,76)`, `W (R,B,C)`, `H2_I (R,C)`, `H1_I ()`, `Hsym_lower (2926,)`;
  - the Givens tree `tree_edges (75,2)`.
- Each ANGLE_k circuit is an XOR oracle that loads a batch of J angle words of `brot` bits for every address a < 76 + R·B.
  - Registers: `selection` (exactly ceil(log2(76+R·B)) qubits) and `word_0..word_{J-1}`.
  - No `Z_POW`. Every circuit must be ≤ 128 qubits.
- The verifier simulates every address 64 times, forward and in reverse.
- Rejection gates: `error_1` or `error_2` > 20 mHa, `Λ ≤ 49.0`, or `E_gap ≤ 3.914898` Ha. The shift `S, β₁` is fixed to the baseline's, and the submitted `H1_I`/`Hsym_lower` are ignored.
- Cost: `λ_eff · T_total · Q_total`, with `λ_eff = √(E_gap(2Λ − E_gap))`.
  - T_total and Q_total cover the whole block encoding: the simulated ANGLES Toffolis (both passes) plus the `SpinFreeData_V1` cost model for the state preps and Givens rotations.
  - Temporary qubits are shared as a max, not a sum.
  - Full contract: `verifiers/dfthcsos/SCORING_README.md`.
- Reference: λ_eff 49.301369, T 93,237, Q 730. **Cost 3,355,599,588.3155365**. It is deterministic and matches the README exactly.
- Runtime: 46 s full locally, including a 10 s FCIDUMP read (128 MB, which the verifier needs); 83 s full on Kaggle; 15–31 s in smoke.
- The float result differs in the last digit: 3,355,599,588.3155375 on Kaggle vs …3155365 locally. The pinned reference is Kaggle's.

## Submission format

A zip containing:
- `invsqrt.kmb|kmx`;
- `dqi.kmb|kmx`;
- `dfthcsos/` with `angle_k_*.km[bx]` and `submission.npz`.

Rules the metric enforces:
- Files are found by glob anywhere in the zip, and exactly one per name is allowed.
- Every file must be a regular file: no links, and no `nlink > 1`.
- Allowed kickmix instructions: X, CX, CCX, Z, CZ, CCZ, Z_POW, NEG, SWAP, CSWAP, R, HMR, BIT_INVERT, BIT_STORE0/1, PUSH/POP_CONDITION, INFO_TAG, DEBUG_PRINT.
- Qubit and bit ids must be below 699,050. Register limits: invsqrt 1, dqi 4165, dfthcsos 128. Every register must be named.
- The npz must use format 1.0 headers, plain dtypes, and at most 64 MB of arrays.

Upload is from a local file (`kaggle competitions submit <comp> -f submission.zip -m …`). Whether `-k/-v` can submit a notebook's output for a non-code competition is not verified (the CLI help says code competitions only), and we did not try.

## How the official metric evaluates

The notebook is `metric/google-quantum-ai-metric`, with its docker image pinned to `gcr.io/kaggle-images/python@sha256:81b1e7c4…`.
- `generate_standard_submission` reads the verifiers and `kickmix.so` from the competition data mount (`/kaggle/input/competitions/google-verifiable-quantum-circuit-compilation/{kickmix,verifiers}`).
- It checks every file first (the rules above), then runs each scored (benchmark, split) row's verifier with that row's secret `seed_salt` (≥ 32 chars), in random order.
- `score()` returns the geometric mean of `baseline_cost / cost` per split, where `baseline_cost` is the reference's cost under that split's salt.
- `verification_shot_divisor` is a testing hyperparameter and is 1 on Kaggle.

Randomness:
- invsqrt: only `HMR`/`R` outcomes (inputs are enumerated).
- dqi: inputs plus measurement outcomes (ε₊ uses 102,400 shots).
- dfthcsos: measurement outcomes, 64 per address.

A circuit with rare-branch bugs can pass one salt and fail another. Public notebooks therefore check candidates at 8 salts before shipping.

## What runs where

- **kickmix.so** is a Linux x86-64 CPython extension built for **CPython 3.13**. It fails to import on 3.12 (`undefined symbol: PyObject_ClearManagedDict`).
  - The desktop's system `python3` is 3.12. uv's `cpython-3.13.12` (already installed under `~/.local/share/uv/python`) with numpy and scipy imports it and runs every verifier.
  - On Kaggle it works on the current default CPU image (Python 3.13.18, 4 CPUs). `data_sha` (verifier sources plus `kickmix.so`) matched between the local mirror and Kaggle.
- **Local (16 cores, 15 GB):** the invsqrt verifier at full shots (~2.5 min); dfthcsos at full shots (~45 s; needs the 128 MB FCIDUMP); every smoke check. Not dqi at full scale: its 886 MB reference and ~6 GB per worker don't fit.
- **Kaggle CPU (4 cores, ~30 GB):** everything. A full evaluation of the three reference circuits takes ~19.5 min (invsqrt 14, dqi 4, dfthcsos 1.4). The official metric quotes ~45 min, since it verifies under two salts.
- Competition files: ~1.3 GB in total, of which `sample_submission/dqi.kmb` is 886 MB and `FeMoCo76o113e.fcidump` 128 MB. Everything else is small. The local mirror used for tests is all of it except `dqi.kmb`.

## Rules relevant to us

- 5 submissions per day; 2 final selections.
- Teams of up to 5; merger deadline 2027-01-13.
- Final submission deadline: **2027-01-20**. Longest Leader prize window ends 2027-01-04.
- External data and tools are allowed if public and reasonably accessible (Reasonableness Standard).
- Automated tools: "AMLT" are explicitly allowed if licensed. The description invites the use of "AI coding agents" in a closed verification loop, so agents are expected.
- No private sharing of code or data outside the team; public forum or notebook sharing is fine.
- Winners license under Apache 2.0, and must deliver reproducible code and a methodology description.
- Data is Apache 2.0.
- Prizes:
  - 6 leaderboard places ($50k / $25k / $10k / 3 × $5k);
  - $10k per task for the best single-task score among selected submissions;
  - the Milestone prize (2026-11-20, already passed) and the Longest Leader prize, both of which need public notebooks.
- Hand labelling of test data is forbidden, which doesn't apply here.

## Leaderboard (2026-11-28, `kaggle competitions leaderboard -s`)

Top public scores:

| Rank | Score |
|---:|---|
| 1 | 34.773 |
| 2 | 34.606 |
| 3 | 34.124 |
| 4–20 | 33.3–33.8 |

Most of the board sits at 33.2–33.5, built from merged public circuits. The best public per-task costs, from public notebook tables:

| Task | Cost | Ratio | Circuit |
|---|---|---:|---|
| invsqrt | ≈ 60,769 | ≈ 34.2 | 37 qubits |
| dqi | ≈ 3.05e11 | ≈ 80 | 900 qubits, ~316k Toffolis |
| dfthcsos | ≈ 2.49e8 | ≈ 13.5 | — |

The GM of those three ratios is about 33.3. The frontier (top-3) is about 34.1–34.8.

## The harness's exact_objective path (as built)

- **Solution contract.** `solution.py` defines `build(out_dir, tasks=None)` and writes each task's files into `out_dir` in the submission layout (`invsqrt.kmb|kmx`, `dqi.kmb|kmx`, `dfthcsos/…`).
  - `tasks` is the experiment's target tasks (`hk.TARGET_TASKS`); `build(out_dir)` is accepted too.
  - A task it doesn't write is scored from its fallback. It may read the competition data (`hk.comp_path(...)`, `hk.COMP_DIR`) and use `hk.time_left()`, `hk.MODE`, `hk.report()`.
- **Evaluator.** The evaluator is `kit/evaluators/quantum.py`, copied into the workspace at onboarding as `comps/<slug>/evaluator/evaluator.py` and hash-pinned (`evaluator_sha` in HK_RESULT and the manifest).
  - It uses the metric's file checks and the verifiers' own `verify()` calls, with one harness salt (`DEFAULT_SALT`), or several with the worst cost kept.
  - It also records `data_sha` (the verifier sources plus `kickmix.so`), so a competition data update is visible.
- **Fallback.** Tasks not built are not re-verified: the cost comes from `fallback[task]` = the champion's verified artifact for that task (same salt, full shots, so the cached cost is exact), or else the reference cost.
- **Reference costs**, under `DEFAULT_SALT`, full shots, Kaggle CPU: invsqrt 2,076,774.233715282; dqi 24,439,477,001,569.883; dfthcsos 3,355,599,588.3155375.
- **Smoke mode** is a validity check with approximate costs:
  - invsqrt: 131,072 strided inputs;
  - dqi: 4,096 shots (R = 2.98 instead of 1.19 at full shots);
  - dfthcsos: 4 shots per address.

## Runs (Kaggle CPU, private script kernels)

`build` copies the sample submission's three artifacts.

| Kernel | Mode | Result | Runtime (score cell) |
|---|---|---|---|
| `hk-gq-objective-smoke` v1 | smoke | ok=true; invsqrt ratio 1.000004, dfthcsos 1.0 (dqi smoke cost 6.12e13: R = 2.98 at 4,096 shots, so smoke scores aren't comparable) | 77.5 s: build 9.5, eval 62.7 |
| `hk-gq-objective-full` v1 | full, dqi reference unknown (placeholder 1.0) | ok=true; measured the dqi reference cost; submission.zip complete, 122.9 MB; hk_artifacts/ written | 1,194.5 s: build 10.5, eval 1,160.5 |
| `hk-gq-objective-full` v2 | full, pinned reference costs | ok=true; **score 1.0 exactly** (every ratio 1.0); same pred_hash and costs as v1 (deterministic); submission.zip complete, 122.9 MB | 1,073.2 s: build 9.3, eval 1,042.6 (invsqrt 769, dqi 195, dfthcsos 78) |

Local runs:
- The same smoke kernel with invsqrt + dfthcsos takes 32 s on 16 cores.
- `kit/tests/test_quantum_evaluator.py` takes 118 s, plus 113 s for the `HK_SLOW` full-invsqrt test. All pass, including parity with the official metric's `read_circuit` and `score()`.

## Unclear / open

- The dqi reference cost under Kaggle's secret salts. We match their method (sample submission under the same salt), so ratios transfer only if the reference's own dqi cost barely moves between salts. The public notebooks say it moves about 0.5% between salts for good circuits.
- Whether the CLI can submit a kernel's output for this (non-code) competition. Otherwise LB probes upload a locally downloaded zip, which can be ~900 MB if it contains the reference `dqi.kmb`.
- The metric pins its docker image; our kernels use the default image. If Kaggle's default image moves off CPython 3.13, `kickmix.so` stops importing (pin `docker_image` in JobSpec to the metric's digest to be safe).
- "kickmix should be on PyPI soon", after which the competition data copy will be dropped and the metric migrated. The evaluator's `data_sha` will change, and `find_comp_dir` assumes `kickmix/` is in the data.
- The competition pages named in the brief ("How to Play", "Getting Started: Test Locally & Submit", "Quick Start Agent", "FAQ") are not among the 8 pages the CLI lists (rules, Description, Evaluation, Timeline, data-description, Prizes, abstract, Domain Context). The official starter is the notebook `sohier/verifiable-circuit-compilation-starter` (dfthcsos rebuild, ~10 min, needs internet for Qualtran) plus the dataset `sohier/verifiable-circuit-compilation-starter-kit`.

## Fallback design (why)

The three tasks are independent, and an experiment usually targets one of them.
- **Scoring.** The overall score of an experiment = the GM over tasks:
  - built tasks: freshly verified costs;
  - unbuilt tasks: the champion's per-task cost (else the reference).
- **No re-verification of unbuilt tasks.** Verification is deterministic for a fixed artifact (seed = SHA-256(kmb) + salt), so a cached full-shot cost under the same salt is exact. Re-verifying wastes up to 19 min per run (invsqrt alone takes 13 min).
- **Champion state should be per task:** `{task: {exp, cost, sha256}}`. The overall champion is the GM of the per-task bests. That is what the fallback map carries, and promotion is per task.
- **submission.zip** is assembled in full runs from the built tasks plus the fallback artifacts:
  - champion tasks: from an attached source that holds `hk_artifacts/manifest.json` + `<task>.zip` (exp and sha256 checked);
  - reference tasks: from the competition data.
- **Robustness.** Before an LB probe, re-verify a candidate's built tasks under extra salts (`ObjectiveOpts.salts`; cost = worst). A wrong rare branch fails the whole submission on Kaggle.
