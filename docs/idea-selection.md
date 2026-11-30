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
