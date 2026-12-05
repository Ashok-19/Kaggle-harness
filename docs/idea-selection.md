# Idea selection by expected gain per token (research item 4)

Status: revised after an Opus review (30 Nov 2026). The bandit is dropped; the section below is the design to build.

## Today

`ideas::pick_next` (`ideas.rs:331`) works in this order:
1. a user idea when its share is due or its deadline is near;
2. a research idea when the research share is due;
3. otherwise the lowest strategist priority (1-5), oldest first.

The tabular path (`lanes::select`) adds family quotas and the minor-gain trap. Nothing uses what each family has already cost or returned. On gq, 54 experiments ran before any promotion, and the strategist kept proposing families that had already been refuted.

## Revised design (to build)

The review checked this against gq's real data:
- 85 rows with 0 promotions, so nothing exists to learn from;
- 72 ideas with 72 different family labels, so every family is new;
- almost no per-family $ history;
- 34 of 85 rows are `worker_failed`, at least 16 of them harness faults.

A bandit would only have shuffled the queue. Build this instead:

1. **A canonical family key in code**: the task plus the normalised label head. A new label merges into an existing key when word Jaccard ≥ 0.6. Used by `family_table`, `charge.rs` and the picker.
2. **Informative runs** leave out harness faults: restart interruptions, harness errors, context ceiling, limits.
3. **Ordering:** for strategist ideas in `pick_next`, fewest informative runs on the key, then priority, then age. No RNG and no $. One shared `order()` serves `pick_next`, `select_idea`'s re-pick and the `lanes::select` fallback.
4. **Dead-family gate in `gate_check`:** a key with 4 or more informative runs, no promotion and no near-miss refuses new ideas, unless the idea cites an experiment of that key.
5. **Later: a structured kill check.**
   - The idea carries `kill {metric, op, value}`.
   - The submit carries `step1 {metric, value}`, and the value must appear in this session's analysis or Python output.
   - A failing value turns into refuted with a tombstone, and no build runs.

## Wave 2, group C (built, Dec 2026)

Everything below is code. None of it calls a model.

**Ordering (E3b).** `pick_next` sorts strategist ideas by `(informative runs on the key, priority, est_cost)`, and the stable sort keeps oldest-first after that.
- `est_cost` is the pair (GPU hours, the family's mean weighted tokens per experiment). It compares GPU hours first, because the weekly GPU quota is the scarcer resource.
- GPU hours come from the research fields or the `gpu:<h>` tag, and are 0 for CPU ideas.
- The token mean comes from `charge.rs`'s per-experiment rollup. It applies only once the family has 2 or more charged experiments; before that it is 0.
- Cost only breaks ties, so "fewest runs, then priority" still holds.

**Tombstone matching (D2, `ideas::tomb_rule`).** A draft (text + mechanism) matches a tombstone (claim + reason) when any of these holds:
- (d) word Jaccard ≥ 0.6, the old rule;
- (a) bigram Jaccard ≥ `TOMB_BIGRAM` = 0.35 on stemmed tokens, which catches a paraphrase that keeps the phrases;
- (b) the same canonical family key (`famkey::idea_key`) and word Jaccard ≥ `TOMB_UNI_SAME_KEY` = 0.40;
- (c) the same key and a shared reference: an exp id, an arXiv id, `kaggle:<id>`, or a kernel `owner/slug`.

Other details:
- Keys that end in `unlabelled` never match by key.
- New tombstones store `family_key` and `refs`. For older tombstones both are derived when they are read.
- The refusal names the rule that matched.
- Replaying gq's 91 non-user ideas against the tombstones that existed when each was proposed refuses 0 more ideas than the old rule did. This was a local Python replica without key merging, so the shipping bound of 5 or fewer holds.

**Diversity quota (N1).** A run counts toward the exploration quota (40% in explore) only when two things hold:
- its computed family differs from the champion's;
- its holdout residuals correlate below 0.95 with the champion's.

The champion here is the one recorded on the run (`ExpAnalysis.resid_vs`), not the current one. The residual is pred − y, or one-hot(label) − one-hot(y) for string labels and label metrics, or p_c − 1[y = c] for class probabilities. Cards show `resid_corr`, `disagree` and `novelty`.

**No-parent restart (N1).** A restart is queued when all of these hold:
- 12 scored dispatched runs since the last promotion, counted from the ledger, because the strategist's own stall counter resets;
- phase explore;
- 15 scored runs since the last restart;
- no restart is queued or running.

The harness then queues a priority-1 idea with the ref `restart`:
- It is dispatched without a parent.
- Its brief has no plan, parent slice, code map or component library. It gets the data dictionary, the untapped-signal block and the tombstones instead.
- The lint refuses `hklib` imports in it.

**Drift (D1, `drift.rs`).** The check runs every 25 scored runs and at each phase change, over the last 25 dispatched runs. It measures:
- `modeling_share`: runs that changed the bucket, the representation hash or an estimator keyword literal against their parent;
- `top_family_share`;
- `fault_share`;
- `direction_violations`;
- `user_share_honoured`.

What happens:
- The result goes to `drift.json`, a `drift_report` event, and a 3-line DRIFT block in the strategist brief.
- Two or more flags notify the user and, in explore or exploit, run the existing fresh-eyes strategist on the next tick.
- The share flags need at least 5 analysed runs.

**Untapped signal (S1, `signal.rs`).** The strategist and restart briefs list:
- train-only columns;
- competition files no solution names;
- the train-vs-test adversarial AUC with its separating features, computed in the split kernel;
- columns that no champion-lineage source names.

The split profile now summarises the columns past the first 80 instead of dropping them.

## First draft (superseded)

1. **Family statistics (code, from the ledger, tombstones and charge.rs).** For each idea family (`objective::family_of`, or `family.rs` buckets on the tabular path):
   - **runs:** scored, no-change, refuted and failed;
   - **promotions;**
   - **mean $ per run:** `charge.rs` rollup by family; the global mean until a family has 2 runs;
   - **refuted share:** worker tombstones.
2. **Thompson sampling per pick.** For each family with queued ideas:
   - sample p ~ Beta(1 + promotions, 1 + runs − promotions);
   - value = p × H / cost.
   - H is the family's median relative gain of promotions, or the global median, or 1 when nothing promoted yet.
   - The RNG is seeded from (slug, number of dispatches), so picks are reproducible in tests and logs.
3. **Ordering inside the existing rules.** User and research shares are unchanged and go first. Among the rest:
   - the family with the highest sampled value wins;
   - within it, the strategist's priority, then age;
   - priority 1 still goes first; it's the strategist's "do this now" lever.
4. **Successive halving.**
   - A family's 2nd and later runs wait while any other family with queued ideas has 0 runs. Every family gets one run before any family gets its second.
   - After a family's first run, a "refuted" or "no gain" result halves its sampled value until another family has run.
   - This replaces nothing in `lanes::select`'s quotas: the trap and the quotas apply first.
5. **Exploration floor.** At least 1 in 5 dispatches goes to a family with fewer than 3 runs, while one is queued.
6. **Code over prose for the plan's kill gates.**
   - An idea may carry `projected_gain` and `kill_threshold` (the strategist sets them in `idea_propose`).
   - `experiment_submit` compares the worker's measured Step-1 number (evidence) against `kill_threshold`. Below it, the submission is refused as a candidate and the worker must submit refuted.
   - Ideas without these fields are unaffected.
7. **Visibility.** Each pick writes an `idea_pick` event: the sampled values and the reason. The family table in the goal block gains a "$ per run" column.

## Token and cost effect

Spend moves away from families that keep costing and never promote. Thompson sampling keeps some exploration without a hand-tuned rate.

## Risks

- **Small samples.** That is why the floor exists, and why sampling starts from Beta(1,1).
- **Family labels can be wrong.** The family comes from the idea record; a mislabelled idea pollutes stats.
- **Priority 1 can starve the bandit** if the strategist overuses it. Cap priority-1 ideas at 2 queued per family.
