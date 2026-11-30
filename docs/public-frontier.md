# Public frontier tracker (exact-objective competitions)

Status: built in 0.1.5 (`crates/harnessd/src/public_track.rs`). An Opus agent reviewed the design before it was built; the changes from that review are folded in below.

## Problem

In a deterministic, exact-objective competition, every public notebook's artifacts can be checked exactly and banked if they are better. Before 0.1.5 the harness pulled public work only through a daily auto-ingest (top 5 by score rank) or a manual `hk objective ingest`.

That daily run had four problems:
- It had no version dedupe.
- It never retried: an error just set `last_ingest`.
- It waited for a Kaggle session inside the tick.
- It ranked by a score the listing doesn't expose.

gq forked the 28 Nov frontier (33.259, spliced to 33.290) and stayed there. The 29 Nov run ran as a local verify, died without a result, and wasn't due again for 24 h. By 30 Nov the public titles claimed 33.31–33.328. Every worker was improving a stale base.

`kernels list` has no score field, but public notebook titles almost always state the score.

## What runs

`public_track::pass` replaces the daily block in `tick_objective`.

**Cadence:**
- every 3 h (`PUBLIC_TRACK_HOURS`);
- 10 min after a deferred pass;
- 30 min after an error.

It stops after the final deadline.

1. **List.** `kernels list --competition <c>` sorted by `dateRun`, `scoreDescending` and `voteCount`, 100 each. This is metadata only.
2. **Claimed score** (`parse_claim`). It only orders the work and is never banked or trusted.
   - Take every number with at least 2 decimals; a comma counts as a decimal point.
   - Skip version strings like `33.3.1`.
   - Keep values within 0.8–1.5× of our current overall score (inverted for `min`), so "60,566" reads as 60.566 and falls out of band.
   - The best one in the metric's direction is the claim.
   - Titles without a claim are ignored. They're still reachable by `hk objective ingest --ref`.
   - Telemetry runs under an ideas-only policy too.
3. **Candidates** (`select`), keyed by (ref, lastRunTime):
   - **Tier 0:** the claim beats ours by more than `min_rel_gain`.
   - **Tier 1:** the claim is up to 0.5 % below ours. A notebook that is worse overall can still win a task, because our overall is already best-per-task.
   - Pending and settled versions (banked, no gain, no output, refused) are skipped. A new version is a new candidate.
   - Failed versions are retried after 1 h, up to 3 attempts.
   - A ref with 2 no-gain versions needs a claim above its best earlier one, to limit inflated titles.
   - Order: tier, then claim, then newest. One per author per pass (forks copy titles), at most 6 per kernel.
4. **Gates** (`gate`). Each deferral is logged with its reason, and 6 in a row notify you.
   - **No ingest kernel in flight.**
   - **Our own verifies keep a lane:**
     - with 2 or more lanes, an ingest leaves at least one free;
     - with 1 lane, only when the lane is free and no build is in flight.
   - **A Kaggle session free now.** `Kaggle::try_push_salted` uses `Governor::try_acquire` and returns `None` instead of waiting, because waiting inside the tick deadlocked the loop in 0.1.4.
5. **Ingest** (`objective::ingest_candidates`). Each notebook is re-pulled when the cached code is of another version (`entry_for`), so the licence check and attribution match what the kernel mounts.
   - One private Kaggle ingest kernel verifies every task of every source under fresh hidden audit salts.
   - Promotion is our usual acceptance rule.
   - Per-source extraction errors are caught in the kit, so one bad output doesn't fail the batch.
   - The job is named by `ref@version`, and the salted script is removed after the push.
6. **Outcomes.** `collect_ingest` writes one row per source to `<ws>/public_track.jsonl`. This covers manual ingests too.

   | Outcome | When |
   |---|---|
   | `banked` | one of its results was promoted |
   | `no_gain` | verified, or every task already known |
   | `no_output` | the kernel found no usable output |
   | `refused` | the licence gate refused it |
   | `failed` | the kernel failed, vanished, its result was unreadable, or it passed its timeout + 1 h |

   On failure the pending row becomes Failed, so the verify lane and the in-flight gate are freed, and its Kaggle session is released.
7. **Telemetry.**
   - Event `public_frontier {best_claim, best_ref, ours, candidates, pushed, deferred}`.
   - `ingest_done {promoted, outcomes}`.
   - The strategist's goal block gets "Public best claim X (ref) vs ours Y".

## Known limits

- **What the claim is compared with:** our overall score, not its LB transfer. In gq both agree to 5 decimals. The 0.5 % tier-1 band absorbs small calibration gaps.
- **Retries:** a kernel-level failure retries the same batch, up to 3 attempts. Sources aren't split out one by one.
- **Licence refusals:** they don't pull in a replacement in the same pass; the next pass picks up the next candidates.
- **Splicer notebooks:** a notebook that splices several public sources is credited to the splicer only (`derived_from`), which Apache 2.0 allows.
