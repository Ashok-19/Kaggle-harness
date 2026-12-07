## 0.1.64

**Agents are no longer capped.** Every limit on how much an agent can search, read, analyse or retry is gone or raised far past normal use. What still holds: no holdout labels for any role, the leak guard, your gates (submissions, new public sources), the global Claude usage governor, Kaggle's own quotas, and privacy.

**Web**
- Web search: the cap of 6 per run is gone. The only bound is 200 per session, as a runaway guard.
- WebFetch: works for every role and on any https page (no domain allow-list). It follows up to 5 https redirects and returns up to 120k characters.

**Tools per role**
- Experimenter, on every competition: WebSearch, WebFetch, `kaggle_read`, `read_note`, `paper_search`, `paper_read`, `code_search`.
- Strategist: WebSearch, WebFetch, Read, Grep, Glob; also the paper and code tools.
- Auditor: Read, Grep, Glob, Bash; also `ledger_query` and `kaggle_read`.
- Researcher: Read, Grep, Glob.
- Adapter author: its own tool list and a writable scratch folder.

**Budgets and repeats**
- Per-tool budgets (paper searches, reads, code searches, Kaggle reads, tool-output totals) are gone.
- Repeated calls, file re-reads and near-duplicate ideas now get a short note instead of a refusal.
- The loop stop needs 12 identical errors in a row (was 4).

**Session length**
- Turns: experimenter, adapter author and prior reader 3,000; the other roles 1,500. You can set up to 10,000.
- Timeouts: worker 12 h; strategist and auditor 8 h; researcher 6 h.
- Context ceiling: 900k.
- Retries: 10 debug rounds, 10 pivots, 5 restart resumes, 5 loops before an experiment fails, 10 adapter re-authors. A family counts as dead after 6 informative runs (was 4).

**Sandbox**
- Worker CPU: 8 CPU-hours per run (was 10 minutes).
- Bash: 10 min per command by default, up to 3 h.
- Default jail: half the machine's RAM (at least 4 GB), 2,048 tasks, 8 GB work disk, 4 GiB /tmp.
- Analysis on our own sample: 10 min, 2 cores, 4 GB, 30k characters of output.
- Saved limits that were exactly the old shipped defaults move to the new ones automatically. Values you set yourself are kept.

**Kaggle kernels**
- Full runs and refits get the whole Kaggle session (12 h minus 15 min to save output).
- `kaggle_analyze` waits up to 25 min and returns 30k characters.

**Reading and briefs**
- Larger outputs: tool output 40k characters, Kaggle read pages 25k, paper sections 25k, code files 2,000 lines, Bash output 30k, briefs and cards larger.
- Up to 20 ideas per proposal and 15 ideas and facts per verdict.
- A failed Kaggle read can be retried after 1 h (was 24 h).

**Research**
- Up to 20 researcher runs a day in every phase, 5 asks per run, 10 open questions.
- Research ideas keep their reserved share as a floor, not a cap: a research idea with higher priority goes ahead of the others in any phase, including the last week.
- GPU estimates up to 30 h are accepted (the GPU check still uses your real weekly quota).
- The rule that half of research ideas must change a lever or family is gone.

**Kept on purpose**
- `kaggle_analyze` runs only on exact-objective competitions. On holdout competitions it would mount the full train file, holdout labels included. There, heavier measurements run through `experiment_submit` (smoke kernel and full run).
- Local checks stay light: smoke mode and 1 worker. Heavy work goes to Kaggle.

**Leak scan:** a scan that was pushed after earlier refused pushes no longer shows the old refusal as its error.
