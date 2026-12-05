# Wave 2: implementation design

Scope: the Wave 2 rows of [review-2026-12.md](review-2026-12.md) (E1–E3, V1–V3, N1, S1, D1, D2, T1–T5, T6a, X1). This design builds on the wave-1 work: the out-of-fold blend (`bank::oof_blend`), one bootstrap rule (`accept::decide`), adapter fixed resamples, and the vault keyed by uid. Hard rules: the unmodified `claude` CLI only, zero extra spend, guards in code, heavy compute on Kaggle or Colab, and the user's gates stay with the user.

Every new `Comp`, `State` and `BankRec` field is `#[serde(default)]`, so old workspaces load unchanged. A feature that needs data an old workspace lacks turns itself off for that workspace and says why in an event.

## Declined or changed

| Item | Decision | Reason |
|---|---|---|
| T2: move `plan_text` into the system suffix | **Declined.** The directions part is kept. | Under a stall the plan changes about hourly (`PLAN_VETO_H`). Each change rewrites the cached system prefix for every role: about 3–4k tokens at 2×, so about 7k weighted. Moving it saves about 285 weighted tokens per spawn (150 tokens at 2× instead of 0.1×). That breaks even only at about 25 spawns per plan change, and we see 4–8 an hour. |
| T5: code mode for the auditor | **Declined.** The auditor gets the minimal tool set only. | The auditor makes 1–2 calls per run. `hk_script` adds a tool definition to the prefix and saves nothing. |
| E1: logit blending for AUC | **Declined.** AUC keeps the rank average. | AUC only uses ranks, and a rank average needs no probabilities. Offering both would add a selection step that the out-of-fold check would have to pay for. |
| V1: "a tighter bar" on its own | **Changed.** | gq's failure was stalling (85 rows, 0 promotions), not false promotions. The main lever is a margin (seed σ, as in the Ladder of Blum & Hardt 2015). The exponent tightens only modestly, and only after replay on real ledgers. |
| D1: drift audit by the auditor model | **Changed to code metrics.** | Rules belong in code, and this costs no tokens. Flags feed fresh-eyes, which already exists. |
| E2: refit "gated by approval" | **Clarified.** | Refit kernels are only compute: they start when the gate opens. The user's approval chooses which file (as-is or refit) is submitted. Nothing is ever auto-submitted. |
| Wave-1 residual | **Fix in E1.** | `bank::blend` admits earlier harness blends as members (blends are banked through `finish_external`). Members must exclude `harness_made` rows. |

---

## Group A: validation (V1, V2, V3)

### V1: seed-σ margin and the multiple-testing bar

**Behaviour**
- After each promotion in explore or exploit, the harness queues a *reseed*: the champion's solution, unchanged, run with `seed = comp.seed + k`.
- The reseed costs one Kaggle CPU kernel and no Claude tokens. It is banked, so blends get seed averaging for free.
- A reseed is never promotable, like a public twin.
- `σ_seed = sqrt(mean((s_a − s_b)² / 2))` over the latest `SEED_PAIRS_MAX = 5` (champion, reseed) pairs of the epoch.
- Acceptance uses `min_effect = SEED_Z · σ_seed`, with `SEED_Z = 1.0`.
  - At z = 1, a null candidate clears the seed part about 24% of the time (P(N(0, 2σ²) > σ)), and the bootstrap must still pass.
  - A real gain of 2σ passes the margin about 76% of the time, so power holds.
  - Before the first pair exists, the margin is 0 (today's `context::MIN_EFFECT`).
- `reuse_adjusted` gets an exponent constant: `REUSE_EXP`, changed from 0.25 to **1/3**.
  - K = 10 needs 0.907 (was 0.887); K = 100 needs 0.957 (was 0.937). The 0.99 cap stays.
  - The change ships only if the replay below shows that at most 1 of the past real promotions on titanic and gq would flip.

**Files**
- `accept.rs`:
  - `pub const REUSE_EXP`, `SEED_Z`, `SEED_PAIRS_MAX`;
  - `pub fn seed_sigma(pairs: &[(f64, f64)]) -> Option<f64>`;
  - `pub fn min_effect(st: &State) -> f64`;
  - `pub fn replay(rows, preds_of, labels) -> ReplayReport`, which re-decides every past comparison under the new rule.
- `step.rs`: replace `context::MIN_EFFECT` at the three acceptance calls with `accept::min_effect(&st)`. `wants_champion` is false for `meta.kind == "reseed"`. Record the pair in `State.seed_pairs`.
- `lanes.rs`: dispatch `reseed:<exp>:<k>` refs through the existing rerun path, with `RunOpts.seed_offset`.
- `kernel.rs`: `RunOpts.seed_offset: u64` → `cfg["seed"]`.
- `daemon.rs::after_row`: queue the reseed after a promotion, at most one pending.
- `main.rs`: `hk accept-replay <slug>`. It is local Rust over stored predictions, which is light work.

**Back-compat:** the margin stays 0 until pairs exist. A solution that hard-codes its seeds gives σ ≈ 0, which is harmless. `lint.rs` warns about a literal `random_state=` that doesn't use `hk.SEED`.

**Tests**
- `seed_sigma_from_pairs`.
- `reseed_never_promotes`.
- `null_candidates_rarely_promote`: 200 synthetic null candidates through the full acceptance path. Expect at most 2 false promotions across 3 seeds.
- `replay_matches_history_on_fixture`.
- No live benchmark is needed.

**Cost:** one CPU kernel per promotion. At most 5 per epoch count toward σ; later ones are still banked.

**Risks**
- Reseeds use lane time. They use the free lane only, never displacing a queued idea in converge or later phases.

### V2: the LB trust model

**Behaviour: work in deltas between consecutive probes, so the unknown holdout→LB offset cancels**
- For probe k, compared with the previously probed champion j:
  - `ΔH = H_k − H_j`;
  - `σ_Δ² = σ_pub² + σ_hold²`.
  - Each σ is the sd of the paired score difference of the two candidates' holdout predictions, bootstrapped at size `n_pub` and `n_open` (`B = 500`).
- Card interval: ΔLB ∈ ΔH ± 1.645 σ_Δ. `z_k = (ΔLB − ΔH) / σ_Δ`.
- **Transfer break:** `z ≤ −2.5` on 2 consecutive probes, same sign. A false alarm per pair is about 1.5e-4.
  - The break raises a `transfer_break` event, notifies the user, and wakes the auditor with the numbers.
  - An auditor `cv_change_propose` that cites a transfer break is refused in code unless `lbtrust::break_confirmed(ws)`.
- **Probe skip:** an automatic probe is skipped (no submission spent) when `|ΔH| < PROBE_MIN_Z · σ_pub`, with `PROBE_MIN_Z = 1.0`, because the LB can't resolve the change. The user can still probe by hand. The first probe of an epoch is never skipped: it checks the submission format.
- `n_pub = round(comp.public_share × n_test)`.
  - Kickoff's extractor quotes "approximately X% of the test data". Unquoted means None.
  - With None, today's behaviour stays (`lb_noise`, no automatic break and no skip), and the app shows "public share unknown: `hk comp set public_share`".

**Files**
- New `lbtrust.rs`: `delta_sigma`, `probe_z`, `break_confirmed`, `should_skip_probe`.
- `model.rs`: `Comp.public_share: Option<f64>`; `TransferPoint.z: Option<f64>`.
- `ops.rs`: `record_lb` computes and stores z; `auto_probe` calls `should_skip_probe`.
- `cv.rs::propose_change`: the guard.
- `kickoff.rs`: the extractor field.

**Tests**
- `delta_cancels_offset`.
- `two_probe_break_needed`.
- `skip_when_unresolvable`.
- `auditor_break_refused_without_evidence`.

**Cost:** zero tokens. Probe skips save submissions.

### V3: two-slice vault

**Behaviour**
- At a new split with `n_holdout ≥ CANARY_MIN_HOLDOUT = 1000`, a canary of `CANARY_SHARE = 0.10` is sealed by hash (salt `canary|`), in whole blocks, from the open part. The vault stays at 0.20.
  - Below 1000, the canary would have under 100 rows and could only catch gross overfitting, which is not worth the 10% power loss on the open holdout.
- **At exploit entry** (in `deadlines()`, on the phase change to exploit, once per epoch):
  - the current champion is compared with the epoch's first champion on the canary, using the same paired bootstrap;
  - flag `holdout_optimism` when the open-holdout P was ≥ 0.95 but the canary's P(better) is < 0.5.
- **On the flag:**
  - `State.holdout_suspect = true`, so the reuse bar is floored at 0.95 for the rest of the epoch;
  - the user is notified;
  - a Cv fact goes to the strategist;
  - the auditor is asked for a `cv_change` (the user's gate).
- The canary is read once. After that it counts as spent: it is only ever used as refit training data (E2). The final vault is read only at T-72h, as now.

**Files**
- `vault.rs`: `carve(.., canary: bool)` writes `canary_labels.csv` / `canary_uids.json`; `pub fn check_canary(ws, comp) -> Value`.
- `daemon.rs::deadlines`: one call.
- `step.rs`: the floor in `min_p`.
- `isolate.rs`: the data kernel's holdout features still include canary rows (B9 logic skips rows without open labels).

**Back-compat:** only new split epochs get a canary.

**Tests**
- `canary_disjoint_from_open_and_vault`.
- `canary_read_once`.
- `optimism_flag_floors_bar`.
- The `e2e_label_isolation` red-team test is extended to canary labels.

---

## Group B: ensembling and refit (E1, E2)

### E1: ensembling for every metric

**Solution interface**
- `predict_proba(model, x)` is optional.
  - Binary: shape (n,) or (n, 2) → P(positive).
  - Multiclass: (n, n_classes) in the kit's `classes` order.
- `score_cell.py::_run` calls it only if it is callable, and validates it with the existing `_validate(multi_proba=True)`. It writes `hk_holdout_proba.csv` and `hk_test_proba.csv`, covering every holdout row, vault and canary included.
- `predict()` still produces the run's scored labels, so the acceptance of single runs is unchanged and old solutions keep working.
- A `predict_proba` failure is recorded in `res["proba_error"]` and never fails the run.

**Blending, by metric** (`blendable` becomes `blend_kind(comp) -> Option<BlendKind>`)

| Metric | Space | Members need | Output |
|---|---|---|---|
| rmse, mae, rmsle, mcrmse | linear; weights shared across targets | preds | values |
| logloss, binary | **logit** (clamp 1e-6) | preds | sigmoid |
| logloss, multiclass | per-class probabilities, shared weights, rows renormalised | preds (already a matrix) | probabilities |
| auc | rank average (unchanged) | preds | ranks |
| accuracy / f1, binary | probability + **harness threshold** | proba | labels |
| accuracy, multiclass | probability, argmax | proba | labels |

- **Thresholds are out of fold.** Inside `oof_blend`, the fit folds choose the weights and then the threshold (a 200-point quantile grid, `THRESH_GRID = 200`). Both are applied to the held-out fold.
- The test threshold is refitted on the full open holdout after acceptance, like the weights.
- The OOF labels go to `hk_holdout_preds.csv`, so `rescore`, acceptance and the vault check are unchanged.

**Stacker:** `stack_oof` fits an L2 logistic model (or ridge for regression) on the members' logits or values, with non-negative coefficients (Breiman 1996) and a free intercept.
- λ is chosen from {0.1, 1, 10, 100} by an inner 3-fold split inside each outer fold.
- The outer folds are the same `blend_folds`, so the score is nested out-of-fold.
- It runs only when `n_open ≤ STACK_MAX_ROWS = 200_000` (n × 20 members × 8 B ≤ 32 MB, light enough for local work) and there are at least 3 members.
- The stacker replaces the hill-climb blend only if its OOF predictions beat the blend's OOF predictions by paired bootstrap with P ≥ 0.8. That choice counts as one extra comparison in `epoch_comparisons`.

**Adapter `combine(preds_list, weights)`**
- Optional; blending stays off without it.
- Greedy equal-weight forward selection (at most `ADAPTER_BLEND_MAX = 4` members from at most 8 banked candidates), cross-fitted on 2 halves of the holdout groups: members are chosen on half A and judged on half B, then swapped.
- It runs as a harness CPU kernel, `kit/adapter_blend.py` (adapter metrics can be slow), never locally. Acceptance uses `vault::paired_from_resamples`.

**Files**
- `bank.rs`: keep the I/O and final picks.
- New `blend.rs`: `BlendKind`, `oof_blend` (moved here and generalised over a `Space` trait: `to_space`, `from_space`, `decide`), `tune_threshold`, `stack_oof`.
- `model.rs`: `BankRec.holdout_proba`, `test_proba: Option<String>`.
- `kit/score_cell.py`, `kit/hk_kit.py` (`hk.classes()` helper), `kit/adapter_blend.py`, `adapter.rs` (detects `combine`).
- `package.rs`: the blend spec gains a `space` and a `threshold`, which the package cell applies.

**Tests**
- `noise_members_rejected_{accuracy,f1,mc_logloss}` (3 seeds, 20 members).
- `threshold_is_out_of_fold` (a model that is perfect on one fold is not rewarded).
- `logit_blend_beats_linear_on_fixture`.
- `stacker_needs_to_beat_blend`.
- `old_solution_without_proba_unchanged`.
- `blend_excludes_harness_blends`.
- kit: `test_predict_proba_optional.py`.
- Colab: `HK_EXEC_COLAB` score-cell run on a binary-f1 fixture.

**Cost:** zero tokens. The blend and stacker are local and light; adapter blends cost one CPU kernel.

### E2: endgame refit

**Behaviour**
- When the final-pick gate opens (T-72h), each pick (or each member of a pick that is a blend, at most `REFIT_MAX_KERNELS = 6`) gets a **refit kernel**: the same `solution.py` sha, trained on fit + open holdout + spent canary. The final vault stays sealed.
- **Frozen iteration counts** come from a new kit call, `hk.freeze(name, value)`:
  - in full mode it records the value in `res["frozen"]` and returns it;
  - in refit mode it returns the recorded value × `REFIT_ITER_SCALE = 1.0`. No extrapolation: any scaling would itself be unvalidated.
- **Eligibility, in code:**
  - the AST lint (B7b's checker) finds no early-stopping construct (`early_stopping_rounds`, `callbacks=[...early_stopping...]`, `EarlyStopping`, `n_iter_no_change`), or every one of them goes through `hk.freeze`;
  - otherwise the gate says "as-is only".
- **Check:** the refit is compared with its as-is pick on the final vault by paired bootstrap.
  - Recommend the refit unless it loses on the vault with P ≥ 0.8, or its test predictions correlate below `REFIT_MIN_CORR = 0.95` with the as-is pick (a broken refit).
  - For a blend, the same weights are applied to the refitted members.
- **The gate:** per pick it shows as-is and refit, the vault numbers, and the recommendation. Approval records the user's choice per pick, and `do_submit` sends the chosen file.
- If the refits aren't done when the user approves, as-is is submitted and the user is told.
- Wave 2 scope: tabular holdout competitions only. Code and adapter competitions get "as-is only" (refit needs a new rehearsal or adapter `load` on the vault).

**Files**
- `kernel.rs`: `Mode::Refit`.
- `kit/isolate_job.py`: `mode="refit"`, which writes `hk_data_refit.parquet` (labels for fit + open + canary) and vault features without labels.
- `kit/score_cell.py`: a refit branch, with no holdout predictions except the vault rows.
- `kit/hk_kit.py`: `freeze`.
- `lint.rs`: `refit_eligible`.
- `daemon.rs::final_pick`: launch the refits and add their data to the gate.
- `ops.rs`: the `do_submit` file choice.
- `vault.rs`: `check_refit`.

**Tests**
- `e2e_refit_isolation`: no vault label under the refit kernel's input.
- `freeze_roundtrip`.
- `ineligible_without_freeze`.
- `gate_submits_only_the_chosen_file`.
- `late_refit_falls_back_as_is`.
- One Colab-backed end-to-end run on the titanic fixture.

**Cost:** at most 6 CPU kernels, each about 1.25× a full run, once per competition.

**Risks:** a refit is unvalidated on the open holdout by construction. The vault is its only check, and it is small. That is why the fallback is as-is and the user decides.

---

## Group C: search quality (N1, D1, D2, S1, E3b)

### N1: prediction-space novelty, a diversity quota, and a no-parent restart

**Card fields** (computed in `step.rs::public_analysis`, where the labels are already local)
- `resid_corr`: Pearson correlation of the residuals (pred − y; for classification, p − y), candidate against champion, over the open rows.
- `disagree`: the share of labels that differ.
- `novelty = 1 − resid_corr`.
- Added to `ExpAnalysis` and the card's `family_detail`.

**Quota**
- In `daemon::quota_counts`, an off-family run counts toward the exploration quota only if its bucket differs **and** `resid_corr < QUOTA_RESID_CORR = 0.95`.
- A relabelled pipeline whose errors are near-identical is not diversity. `MISLABEL_CORR = 0.97` already treats ≥ 0.97 on raw predictions as the same family, and residuals are stricter.

**Restart**
- **Trigger:** `stall ≥ RESTART_STALL = 12`, which is 4× `STALL_TRIGGER`, so about two failed diverge cycles. It needs phase explore, and no restart within the last `RESTART_COOLDOWN = 15` scored runs.
- **What it queues:** a harness idea with no parent and the ref `restart`.
  - `lanes::dispatch` gives it no parent copy.
  - The brief has no parent slice, code map or hklib section; it gets the data card, tombstones and untapped signal instead.
  - `hklib::kernel_preamble` adds no champion modules.
- At most 1 restart is in flight.

**Files:** `family.rs`, `step.rs` (card), `daemon.rs` (quota and trigger), `lanes.rs`, `context.rs` (skip lib when `restart`, one condition).

**Tests:** `resid_corr_detects_clone`, `quota_ignores_lookalike`, `restart_brief_has_no_parent_code`, `restart_cooldown`.

### D1: drift audit in code

**When:** every `DRIFT_EVERY = 25` scored rows, and at each phase change.

**What `drift::report(ws)` computes** (pure, over the last 25 rows)
- `modeling_share`: the share of runs whose diff against the parent changed the bucket, `rep_hash`, or estimator keyword literals. `FAMILY_PY` gains a `model_kwargs` extraction on calls named `*Classifier|*Regressor|lgb.train|xgb.train|CatBoost*`.
- `top_family_share`.
- `fault_share` (`famkey::harness_fault`).
- `user_share_honoured`.
- `direction_violations`.

**Flags**

| Measure | Flag when |
|---|---|
| `modeling_share` | < 0.5 |
| `top_family_share` | > 0.8 in explore |
| `fault_share` | > 0.3 |
| `direction_violations` | any |

**Output**
- A `drift_report` event.
- A 3-line DRIFT block in the next strategist brief.
- 2 or more flags trigger `run_fresh_eyes` (bypassing `FRESH_EVERY_D`) and notify the user.

**Tests:** `modeling_share_counts_refactors_as_non_modeling`, `two_flags_wake_fresh_eyes`.

**Cost:** about 150 tokens in the brief.

### D2: tombstone matching

**Match rule:** a draft matches a tombstone when any of these holds:
- (a) bigram Jaccard ≥ `TOMB_BIGRAM = 0.35` on stemmed tokens;
- (b) the same canonical family key (B7a's single helper, `famkey::idea_key`) and unigram Jaccard ≥ `TOMB_UNI_SAME_KEY = 0.40`;
- (c) a shared ref (exp id, kernel ref or arXiv id) and the same key.

The current rule (unigram ≥ 0.6) stays as (d).

**Storage:** `Tombstone.family_key: Option<String>` and `refs: Vec<String>` are filled at creation. Old tombstones are derived lazily: the key from the claim, the refs from `evidence`.

**Thresholds:** set by replaying gq's 72 ideas and their tombstones locally (`hk ideas replay-tombs`). Ship only if 5 or fewer past strategist ideas would newly be refused, and the owner reviews that list.

**Tests:** `paraphrase_caught_by_bigrams`, `same_key_lower_bar`, `ref_overlap`, `unrelated_not_matched`.

### S1: the "untapped signal" block

**Content**
- `split_job.py::profile` lists columns past 80 as a summary instead of dropping them: dtype counts, the 20 highest-nunique names, and a name-prefix histogram.
- New `signal.rs::untapped(ws, comp)`, 15 lines or fewer, covering:
  - train-only columns (`test_cols_missing_vs_train`, auxiliary-target candidates);
  - competition files never referenced by any solution (the file listing minus files opened in `solution.py`, found by AST scan);
  - the top adversarial train-vs-test features with their share;
  - columns no champion-lineage solution uses.
- It goes in the strategist brief and the restart brief.

**Tests:** `untapped_lists_unused_files`, `profile_summarises_past_80`.

**Cost:** about 300 tokens per strategist run.

### E3b: cost-aware tie-break

The `pick_next` sort key becomes `(runs, prio, est_cost, ts)`:
- `est_cost = gpu_hours_est`, or 0 for CPU, plus the family's mean weighted tokens from `charge.rs` once it has 2 or more runs.

It only breaks ties, so the rule in idea-selection.md ("fewest runs, then priority") still holds.

**Test:** `cheaper_idea_wins_tie`.

---

## Group D: tokens, routing and scheduling (T1–T6a, X1, E3a)

### T1: the dictionary

`schema_lines` drops the dictionary and keeps the exclusions. The facts stay stored for the app. live_bench_schema already measured no effect (arms A vs B), so no new benchmark is needed.

**Test:** `data_card_has_exclusions_not_dictionary`.

### T2: directions for the experimenter

`stable_system_suffix` adds `directions::prompt_block(ws, "experimenter")` for the experimenter too. It is stable until the user edits it.

**Test:** `system_prompt_bytes_stable_across_spawns` (an existing test, extended).

### T3: the strategist brief

**Tombstones:** `tombstones_text` gives every live tombstone one line: `id: claim≤80`, the newest `TOMB_LINES_MAX = 80` of them. Older ones are rolled up as `key: n tombstones`.

**Facts:** `facts::brief_section` orders by kind: Data, Cv, Transfer, Metric, Env, Method.

**Test:** `tombstones_one_line_capped`.

### T4: warm-cache preference

- `SlotBook` gains `last_release: HashMap<(slug, role), Instant>`. The want map records the role, so `acquire_slot(slug, role)` changes, at 7 call sites.
- A cold background acquirer yields for at most `WARM_YIELD_S = 20` s to a waiter whose (slug, role) was released less than `WARM_S = 50 min` ago. The cache TTL is 1 h, minus margin.
- **Priority order:** tick, then fair share, then the daily floor, then warm.
- **Saving:** about 1.9 × 6–9k prefix tokens per warm hit.

**Tests:** `warm_waiter_wins_within_share`, `warm_never_overrides_tick_or_floor`.

### E3a: slot weighting

**Weights:** `w = 1.0`.
- × 2 in converge, ensemble or endgame, or after a promotion in the last 24 h.
- × 0.5 with no promotion in 72 h.
- Clamped to [0.5, 2].

**Share:** `share = max(1, round(cap · w_i / Σ w))` over the competitions that want slots. The tick writes `w` into the book.

**Floor:** a competition that wants a slot and has had none for 24 h takes the next free slot whatever the shares say.

**Tests:** `weighted_share`, `daily_floor`.

### T5: engine defaults

- `engine_in` defaults to `own` for every role. The existing init-check fallback to `claude` stays.
- Code mode defaults to on for strategist and researcher only.
- Auditor tools become `result_card`, `ledger_query`, `verdict_submit` and `cv_change_propose`; goal and plan are already in its brief.
- An explicit setting in `engine.json` always wins.

**Evidence:** own-loop.md shows the own engine at equal quality with 35–58% fewer tokens, and code mode 2 of 2 on the long A/B with the strategist role.

**After the flip:** run `live_own_loop_smoke` and `live_bench_kaggle` (`HK_AB_ENGINE=own`) once.

### T6a: tiered routing, built switched off

**Tiers** (`hk-proto/models.rs` `TIERS`)

| Tier | Runs | Candidate model |
|---|---|---|
| `debug_fix` | resume after a kernel failure | haiku |
| `tune_child` | parent in the champion family, idea tagged `tune`/`seed`/`params` | sonnet low |
| `first_draft` | — | role default |
| `strategist_routine` | queue-low wake | sonnet |
| `audit_routine` | non-champion rows | haiku |

**Resolution:** `roles::resolve_tier(role, tier, comp)` returns the tier model only if `<hk_home>/tiers.json` has `enabled: true` **and** a passing benchmark record. `hk tiers enable` refuses otherwise.

**Always the strong model**, decided in code before tier resolution:
- an auditor run on a row with `wants_champion`;
- any experimenter resume of a run whose smoke score beats the champion's smoke;
- flagged runs: a loop escalation, audit failed, a near public twin, or a leakage or direction flag.

**Benchmark record**
- At least 6 paired runs per arm on `live_bench_kaggle` and `live_bench_schema` (leak and timeseries), with `HK_AB_MODEL` set per arm and `HK_EXEC_COLAB=1`.
- Passes if the lower 90% bound of (tier − base) is at least −δ, where δ = max(0.005, 1 SE of base).

**Cost:** about 1–2M subscription tokens per tier, run when the 5-hour window is idle (`usage.rs`).

**Tests:** `tier_off_by_default`, `enable_refused_without_bench`, `champion_candidate_forces_strong`.

### X1: remove GROBID

Delete `grobid_url`, `find_grobid`, `grobid_pdf` and the TEI parser from `research/read.rs`. The order becomes arXiv HTML, then pdftotext. Stored docs with `source: "grobid"` still load.

**Reason:** it starts a 4 GB container on the owner's desktop.

---

## Groups, file ownership, merge order

| Group | Owns | Shared, small edits only |
|---|---|---|
| A: validation | `accept.rs`, `vault.rs`, `lbtrust.rs` (new), `cv.rs`, `isolate.rs` | `step.rs` (acceptance block), `ops.rs::record_lb/auto_probe`, `daemon.rs::deadlines/after_row`, `lanes.rs` (reseed), `kernel.rs` (`seed_offset`), `kickoff.rs` |
| B: ensembling | `bank.rs`, `blend.rs` (new), `kit/score_cell.py`, `kit/isolate_job.py`, `kit/adapter_blend.py`, `package.rs`, `lint.rs` | `kernel.rs` (`Mode::Refit`), `daemon.rs::final_pick`, `ops.rs::do_submit`, `vault.rs::check_refit` (append), `kit/hk_kit.py` |
| C: search | `family.rs`, `famkey.rs`, `ideas.rs`, `drift.rs`, `signal.rs` (new), `kit/split_job.py` | `step.rs::public_analysis`, `daemon.rs` (quota, triggers), `lanes.rs::dispatch`, `context.rs` (2 lines) |
| D: tokens | `context.rs`, `agent.rs`, `roles.rs`, `hk-proto/models.rs`, `facts.rs`, `research/` | `daemon.rs` `SlotBook`/`acquire_slot` |

- Each group adds its own `Comp`/`State` fields in `model.rs`, in a block marked `// wave2-<group>`.
- **Merge order: A → B → C → D.**
  - B needs A's canary layout and reseeds, which become blend members.
  - C is independent and low-risk.
  - D goes last: T5 changes the engine baseline, which would otherwise confound the live checks of A–C, and D's `context.rs` rewrites rebase onto C's two lines.
- Each merge runs the targeted tests locally. The full suite runs once on Colab after D. The baseline is the 6 known environment failures.
