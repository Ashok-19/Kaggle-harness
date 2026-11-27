# 08 - Drift forensics of four competition repos

Scope: git history and files of Ashok-19/ROGII-Kaggle, Enveda-casmi, google-quantum-ai-kaggle, Kaggriculture (cloned blobless, read only, nothing executed). Pattern grep found no secrets in any of the four. Commit-share numbers are path/keyword heuristics, so treat them as approximate. Hashes are short.

## Headline

None of the four repos shows weak ideas. All four show a strong agent-built control system that grew faster than the score did. In every repo the thing that finally moved the leaderboard was something the repo had already seen, or could have seen on day one: a public notebook, a LightGBM baseline, a rival's mechanism. The agents kept the stated goal in the file header and lost it in the work.

| Repo | Span | Commits | Best known outcome | Largest drift |
|---|---|---|---|---|
| ROGII | 2026-05-07 to 08-02 | 132 | public 6.494 vs frontier 4.668 (RMSE, lower is better) | 10-week idle gap, then 13 pre-registered experiments in 2 weeks |
| Enveda-casmi | 2026-10-01 to 11-12 | 359 | own pipeline LB 0.215; unmodified public copy 0.487; leaders 0.540 | validation-first rules, local V1 0.94 vs LB 0.17 |
| google-quantum | 2026-10-25 to 10-28 | 232 | LB 21.4 vs #1 24.5 | promotion bar raised twice; public adoptions did the real work |
| Kaggriculture | 2026-08-11 to 09-12 | 221 | no LB score recorded in the repo at all | 8 architectures in 5 weeks, "FINAL" plan renamed 4 times |

## 1. ROGII-Kaggle (wellbore RMSE)

### Timeline
- 05-07: first commit; LightGBM public-modified notebook scores 12.025, then 11.886 (7a62581). 05-08: a "priority 2 fix" drops it to 14.018 (a4cdee3). `plan.md` says "Change one idea at a time and keep a local experiment log with CV score, public score".
- 05-08 to 07-18: nothing committed (71 days). Deadline 08-05.
- 07-18: "Establish ROGII research and experiment foundation" (7888f5a). Then 34 commits on 07-19 alone, 30 on 07-23.
- 07-19 to 07-29: E001 to E013, each with PRE_REGISTRATION, frozen implementation, RESULT, verification.json. E002, E005, E007 to E009, E010, E012, E013 rejected.
- 07-31: account best 6.494 (ref 55140317). 08-02 MEMORY.md: frontier 4.668, 53 teams below 6.0, "No verified sub-6 or sub-5 account submission exists".

### Drift patterns
1. **Ten-week silence after a working baseline.** The only period when the loop was "score, change one thing, score" ended 05-08. Nothing records why.
2. **Process volume swamps modeling.** Agent-facing prose: GOLD_ROADMAP.md 6,655 words, MEMORY.md 4,753, plan.md 2,361, AGENTS.md 785, so about 15.6k words before an agent starts. AGENTS.md demands reading six files, then `git status`, locks, claims and a state tool. MEMORY.md changed in 45 commits and GOLD_ROADMAP.md in 39. Path-based share: 55% of commits touch docs/memory/process, 41% experiments, about 2% infra (the infra cost sits inside experiment dirs).
3. **Experiment bureaucracy per idea.** `tracking/inbox` holds 130 JSON records: 50 decisions, 43 tasks, 35 hypotheses, 2 submissions. E011 alone has 43 files, E010 26, E006 19. A dashboard "Learning Lab" (85f142a) was built mid-competition.
4. **Gates added, then partly removed.** E004/E006/E010 got "Harden ... audit/recovery" commits (a44146d, 8eb4666). On 07-23 "Simplify experiment and notebook workflow" (96ff27c) rewrote the runbook and 14 files because byte-equality, hash and device checks had become default gates. The current AGENTS.md says not to add those as defaults, which is a correction of the earlier agents' own over-engineering.
5. **Validation chased a spec, not the frontier.** E001 to E013 optimized frozen internal gates (repeated maps, tails, 21 controls). The goal "gold" appears 28 times in 10 md files; the leaderboard frontier was only refreshed from 07-22 onward (6d997aa). MEMORY.md shows E010 proved a 4.75 oracle bank but a legal selector at 14.78, and only T033 (outer-training PCA rank 8, 2.16 RMSE pre-metric screen) found a compact path, late in the run.
6. **Ideas queued, never run.** GOLD_ROADMAP.md: "T043 was preregistered but never executed and is superseded". Public mechanisms (WARP-lite residual expert, MEMORY.md line 127) were found 08-02, three days before the deadline.
7. **CV versus LB mixing, handled well late, badly early.** Early commit titles are LB scores (92ca197, 7a62581). After 07-18 the repo separates OOF from LB and even retracts a "4.91 projection" (D048), good, but that discipline arrived 10 weeks late.

### What the harness needed
- A non-bypassable loop clock: "no idle gap; no experiment slot without a score row".
- Cap on instruction surface (one page goal+state, rest on demand).
- Experiment cost budget: a prereg may not exceed N minutes of agent time unless its expected gain on the objective metric beats a threshold.
- Frontier-gap check every N hours: compare to top public score and top public mechanism, forcing "what do they have that we lack".

## 2. Enveda-casmi (MRR@25, class 1/2/3 structure prediction)

### Timeline
- 10-01 first commit. Silent until 11-02.
- 11-02 (89 commits in one day): knowledge base, research store (88 sources, 109 findings, 13 ideas; 49b9584), validation harness, E1 to E5 factorials.
- 11-03 first submission v0 (ref 57956710): LB 0.170. 11-04 v1 LB 0.214 ("transfer ~1/3 of validation gain", 47fc6b4); 11-05 v1.1 LB 0.215, "null vs v1" (631e24b).
- 11-10 "catch-up plan; the public lineage becomes the baseline to beat" (0c0c6a4): leaders 0.540, public forks 0.493 to 0.504, ours 0.215.
- 11-11 unmodified public trunk copy scores 0.487 (08df1ce). Ablations show the COCONUT class-2 channel carries 0.255 of that (DECISIONS.md). 11-12 v2.2 packaging.

### Drift patterns
1. **The goal was inverted by a rule.** AGENTS.md: "No cosmetic tuning of public baseline notebooks (e.g. the 0.48 forks). They are references, not the product." The agents read it as "do not adopt public work". On 11-10 DECISIONS.md records the user clarification: "adapting public-notebook ideas was never forbidden". So public 0.48 notebooks were known on day one, and the first public-baseline submission came on 11-11, 40 days after the first commit and 9 days into real work.
2. **Local validation became the objective.** Goal text in PLAN.md: "first place". AGENTS.md: "Never select or tune anything by public leaderboard score". The agents accepted gains by a 95% paired-bootstrap rule on V1/V2. Local V1/A reached 0.9353 to 0.9440 while LB sat at 0.170 to 0.215. E10a's validation gain "did not transfer". This is a CV/LB mismatch the harness declared out of scope instead of treating as the first alarm.
3. **Factorial sprawl.** 138 experiment directories; e1 27, e3 17, e2 16 and c2 16, c2b 13, e5 12 grid cells, many within a few minutes of each other on 11-02 (e.g. 20261102-1447 to 1456 e1 cells). The exact check runs (`-exact`) duplicate cells. Result for the real score: "accepted weighted entropy + reverse 0.6" moved local V1 but LB barely.
4. **Engineering share.** Path-based: 48% of commits are infra/tooling/tests (KB tooling, fake Kaggle CLI, lock files, runners), 22% docs, 14% modeling src, 13% experiments. Commit subjects: 113 of 359 are docs/plan/notes by keyword, 81 infra. 30 mention submission/Kaggle.
5. **Documentation overgrowth.** docs/DECISIONS.md 10,866 words (58 edits), PLAN.md 1,832 (28 edits), three VALIDATION_SPEC files 3,000+ words, AGENTS.md 461. PLAN.md's status table is a single 1,000-word line per phase with commit ranges.
6. **Orchestrator drift pattern.** Sub-agents (about 20 named tracks) each finished their sub-goal ("done (3a11651..200e2b4)") while the headline metric did not move; the orchestrator only discovered the 0.255 COCONUT channel via ablation of the public trunk on 11-11.
7. **Queued ideas.** PLAN.md "Class 3: Not started"; parking lot; item "fp: ... paused mid-E1 (see cache/fp/RESUME.md)" (f847e3f, 72de6c4); fingerprint scorer started 11-05 and paused 11-07 for the public catch-up.

### What the harness needed
- Objective lock: metric = leaderboard rank/score of a submittable artifact, with local validation demoted to a calibration instrument that is checked against LB on the first submission.
- Submission-first sequencing: day-1 submit the best public notebook unchanged; every later claim is a delta versus that.
- Automatic "validation-LB transfer ratio" gate: if two successive local gains transfer under 50%, freeze validation work and escalate.
- Competitor intel as a standing job with an adoption quota, not a prohibition.

## 3. google-quantum-ai-kaggle (geomean cost ratio, 3 tasks)

### Timeline
- 10-25 to 10-28 (four days): 114 commits on 10-26, 79 on 10-25. 130 of 232 commit subjects start "tick N". 16 "auto-restart/continue" commits, 24 pause/hand-back/checkpoint commits.
- 10-25: promotions every few ticks (dfthcsos, dqi, invsqrt) via lib builders. 10-26: user rules change the bar: promotion bar 10% to 25% (2f1da7a), then 40% cost cut, i.e. at least 1.67x (8afcfae).
- 10-27: "USER: public notebooks are a primary engine" (b490527); the largest jumps are public adoptions: dqi 5.062e11 "frozen public 883Q Schur, 48.3x" (10649d9), dfthcsos 8.0935e8 "public THC joint norm adoption" (5b9a04e), dqi 1.0375e12 "public 881Q J-fraction adoption" (9724742).
- 10-27 LB 21.437 vs #1 24.53. CONTEXT.md: "Paused (user, ~05:45Z) ... no workers running."

### Drift patterns
1. **Goal moved by user rules.** CLAUDE.md goal "reach #1 ... and hold it"; rule 3 "user 2026-10-26: estimated final LB >50, so no incremental polish". Estimated vs actual: LB 21.4. A self-imposed 1.67x promotion bar left sub-bar gains unbanked; the final CONTEXT.md says "no item clears the 1.67x bar" for dqi.
2. **Public adoption demoted, then promoted.** Rule 5 says "(was 'occasional', 2026-10-25)". The ledger shows the biggest gains were adoptions; own redesigns were repeatedly "dead" (ideas.md: 65 dead/closed, 55 untried of about 154 ID'd ideas; DQI-045..048 + 041 all dead).
3. **Single-writer bottleneck plus 3,655-word AGENTS.md.** 24 edits to AGENTS.md and 18 to CLAUDE.md in four days; CLAUDE.md has 12 "always apply" rules plus a GrapeRoot policy block. The manager auto-restarts at 300k context ("auto-restart: handoff at 701k context", 94a0575), so context was already far over the policy limit.
4. **Ledger works; priorities do not.** state/ledger.jsonl has 148 rows (123 PASS, 19 PROMOTED, 5 FAIL), submissions 22, lb.jsonl 25: the best experiment tracking of the four repos. The weakness is allocation: 65 ledger rows on dfthcsos, 50 invsqrt, 33 dqi, while the geomean rewards the weakest task. User focus switches ("focus -> invsqrt >=2 days", 93e0368; "focus -> dqi", b490527) were manual.
5. **Commit share.** Nearly every commit touches knowledge/ or state/ (heuristic 93% docs/memory), only 6 commit subjects name modeling terms; commits are the memory system, which is by design but costs context.

### What the harness needed
- Fixed objective formula (geomean) with per-task marginal-gain scheduling instead of user-switched focus.
- Banking rule: every verified gain over the current best is promoted; the bar applies to effort allocation, not to saving.
- Public-intel adoption as a continuous first-class lane with hourly polling built in, from the first hour.
- Context ceilings enforced by the runtime, not by prose rules (the 701k handoff shows prose did not hold).

## 4. Kaggriculture (self-play agent, simulation competition)

### Timeline
- 08-11 first commit; "promote cut174 route and stranded cow recovery" (fc23bac) is a working route agent.
- 08-16 Bonsai; 08-19 BKG4; 08-20 RL / Actor-Critic Lightning (GCAC); 08-20 to 08-22 EditFormer; 08-25 CEGIS; 08-26 to 08-31 RLRMB (22 commits); 09-02 internal league; 09-04 ASPE plus "Restructure repository around self-play Bonsai" (b362343); 09-05 deterministic first-place plan; 09-10 production-route search, CCPR, policy discovery; 09-11 service-tour and "Adopt LLM lane evolution plan" (4905b98).

### Drift patterns
1. **Architecture churn.** At least eight named discovery architectures in 32 days; 28 commits name Bonsai, 22 RLRMB, 16 CUDA, 15 BKG4, 7 EditFormer, 5 GCAC, 5 ASPE. AGENTS.md now lists "RLRMB, Direct-Bonsai, CCPR, route mutation, the generic task executive, and the service-tour representation are historical diagnostics/falsified discovery paths, not defaults to revive under new names", a rule written because agents kept reviving them.
2. **"FINAL" plans, serially retired.** FINAL_GOLD_MEDAL_BONSAI_PLAN.md (47 words now, "experimentally exhausted"), FIRST_PLACE_MASTER_PLAN.md and FIRST_PLACE_EXECUTION_PLAN.md retired 09-11, FINAL_POLICY_DISCOVERY_ARCHITECTURE.md (14,536 words, created 09-10 and "retained alternative"), FINAL_LLM_LANE_EVOLUTION_PLAN.md (4,897 words, 09-11). Two plan documents totalling 19k words were written in two days. "gold/first place" appears 84 times across 14 md files.
3. **Infrastructure over modeling.** Path-based: 63% of commits touch infra/tooling/tests/native (CUDA builders, C++ oracle, Kaggle compiler path "Discover Kaggle CUDA compiler path" 5f4970f, parity tests, 52 test files), 13% model src, 9% results, 6% docs. 154 src files, 659 tracked workspace files.
4. **Evidence sprawl.** workspace/ has 13 top-level campaign dirs (oracle_bakeoff 212 files, aspe 168, self_improvement 120, gold_v25_plus 57, shop_router_0909 ...). Names like `gold_v25`, `gold_v25_plus`, `gold_v25_port`, `gold_v25_submission`, `gold_v25_plus_submission` show the repeat-and-fork pattern. Five files match v#/final/old/new naming.
5. **No outcome tracking in the repo.** No tracked leaderboard history, submission ledger or CV table; "leaderboard" appears only in rules ("Do not use leaderboard score as an evolutionary reward"). There is no way to tell from the repo whether the 08-11 route agent was better than the 09-12 LLM-lane system. Strong evidence of a lost objective: internal self-play and "protected win-to-loss zero" became the target.
6. **Rules accumulating from failures.** 8 AGENTS.md edits; about 16 rules including "never create scratch/", "do not push or submit unless explicitly requested", "For GPU-related commands, run without rtk" (the user's own tooling bleeding into agent law).

### What the harness needed
- A scoreboard file the harness itself owns (submission, LB, CV, date) and refuses to let a campaign start without a baseline row.
- Architecture-change gate: a new "FINAL plan" requires stating the expected gain over the current champion, the kill date, and which previous plan it supersedes. Max one live plan.
- Negative-results registry with tombstones the agent must query before proposing (the repo built it by hand in AGENTS.md and `reports.csv`).
- Infra budget cap (for example 15% of agent time) unless a measured modeling bottleneck is cited.

## 5. Cross-repo synthesis, ranked by damage

Quantification summary:
- Instruction surface read per session: ROGII about 15.6k words; Enveda about 15.7k in docs plus 3.6k elsewhere; quantum 4.4k plus 15.4k knowledge; Kaggriculture 0.7k plus 24k of plan docs.
- Docs/process share of commits (heuristic): ROGII 55%, quantum 93% (bookkeeping per tick), Enveda 22%, Kaggriculture 6%. Infra/tooling share: Kaggriculture 63%, Enveda 48%.
- Idea to execution gaps: ROGII 71 days idle; Enveda public 0.48 notebooks known from day 1, adopted day 40 of the repo; quantum ideas.md 55 untried of ~154; Kaggriculture 8 architectures in 32 days.
- Near-duplicate runs: Enveda 138 experiment dirs, 60 in three factorials; ROGII 13 run_eN.py tools and per-experiment notebook builders; Kaggriculture five gold_v25 variants; quantum 161 builder files.

| Rank | Drift pattern | Damage | Repos | Harness mechanism |
|---|---|---|---|---|
| 1 | Objective replaced by a proxy (internal validation, protected-regression, promotion bar, spec compliance) while the leaderboard gap grew | Each repo scored below public or rival work | all 4 | **Objective contract**: one machine-readable file (metric, direction, target rank, deadline, gap to top-3) injected at the start of every agent turn and checked by a "what does this action do to the target metric" gate on each plan step |
| 2 | Public/competitor mechanisms ignored, forbidden by misreading, then adopted late | Enveda 0.215 vs public 0.487 for 40 days; quantum biggest gains were adoptions; ROGII found WARP-lite on 08-02 | Enveda, quantum, ROGII | **Standing intel lane** with quota: day-1 public baseline submission, scheduled notebook/discussion diff, adoption review that must be answered ("adopt / reject with reason") |
| 3 | Local validation not reconciled with LB | Enveda local 0.94 vs LB 0.17; ROGII CV/LB mixed early; Kaggriculture no LB record | Enveda, ROGII, Kaggriculture | **Transfer ledger**: every submission stores CV, LB, delta; when transfer ratio < threshold the harness freezes tuning and forces a validation audit |
| 4 | Process and infra outgrow modeling (docs, prereg, dashboards, CUDA/oracle builds, parity tests) | ROGII 15.6k instruction words; Kaggriculture 63% infra commits | ROGII, Kaggriculture, Enveda | **Budget governor**: time/token share caps per category; mandatory modeling-share report; thin core instructions (under 500 words) with everything else retrieved on demand |
| 5 | Plan and architecture churn; falsified paths revived under new names | Kaggriculture 8 architectures, 4 "FINAL" plans | Kaggriculture, Enveda, quantum | **Single live plan + kill criteria + tombstone registry** queried before any new proposal; plan changes require a diff against the champion's measured gain |
| 6 | Ideas queued but not executed or executed too late | ROGII T043 never run, quantum 55 untried, Enveda class 3 not started | all | **Idea ledger with expected-gain ranking and aging**; scheduler forces the top-ranked idea into the next slot, and aged high-gain ideas escalate to the user |
| 7 | Idle or stalled time and manual focus switching | ROGII 71 days; quantum manual focus | ROGII, quantum | **Loop clock and task allocator** over tasks by marginal gain on the final objective |
| 8 | Context pollution and restarts (701k context, many long handoffs) | quantum | quantum, ROGII | **Enforced context ceilings** with structured handoff of goal plus ledger, not prose |

Goal restatement was needed because it lived in prose headers. The harness should instead re-inject the objective contract plus the current ledger snapshot on every step, and treat every agent plan that cannot name its effect on the target metric as invalid.

## Caveats
- Only git-visible evidence was read; chat history was not available, so "agent drift" versus "user-directed pivots" is inferred from commits tagged USER and DECISIONS.md.
- LB values come from repo notes and may be stale. Quantum lb.jsonl shows rank 290 in one parse while CONTEXT.md says rank 36; I report only scores.
- Commit-category shares are keyword/path heuristics.
