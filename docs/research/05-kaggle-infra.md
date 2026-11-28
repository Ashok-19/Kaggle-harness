# 05 - Kaggle as compute and submission backend

Date: 2026-11-28. Legend: **[verified]** = I read the primary source or ran the read-only local command; **[unverified]** = snippet, secondary, or self-reported.

Method note: kaggle.com/docs/* pages are JavaScript-rendered and returned only a title to my fetcher, so I could NOT read the official notebook-limits, code-competition, or MCP docs. Those items are marked unverified and need a manual check (listed at the end). Everything about the CLI comes from the local `kaggle` 2.2.5 binary (`--help`) and the kaggle-cli GitHub docs/changelog.

---

## 1. Kaggle CLI / API

Installed locally: Kaggle CLI **2.2.5** [verified: `kaggle --version`]. Source: https://github.com/Kaggle/kaggle-cli (docs in `/docs`; CHANGELOG https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/CHANGELOG.md [verified]).

2.x is much richer than the old 1.x CLI. Top-level groups [verified, `kaggle --help`]: `competitions (c)`, `datasets (d)`, `kernels (k)`, `models (m)`, `files`, `forums (f)`, `benchmarks (b)`, `config`, `auth {login, print-access-token, revoke}`, `quota`, `search`.

### Commands the loop needs

| Area | Commands (all [verified] from `--help`) |
|---|---|
| Kernels | `list, files, init, push (alias update), pull (alias get), output, status, logs [-f], delete, topics` |
| Datasets | `list, files, download, create, version, init, metadata, status, delete, topics` |
| Models | `list, get, init, create, update, delete, instances/variations (+versions create/download/files), topics` |
| Competitions | `list, files, download, submit, submissions, submission <ref>, leaderboard, submission-limits, submission-download, team-submissions, pages, topics` (plus host-only: `create, launch, settings, solution, host-add, data`) |
| Discussion | `forums list`, `forums topics {list, show}`, plus `topics {list, show}` under competitions/kernels/datasets/models |
| Search | `kaggle search <q> --type competition,dataset,notebook,model,user,discussion,benchmark` |
| Quota | `kaggle quota` |

Useful facts:
- `--format json` (or `csv`, `table`) works on list-style commands, with projections like `json(ref,status)`; `topics show` JSON is `{topic, comments}`. Source: https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/docs/output_format.md [verified]. Use JSON everywhere in the harness.
- `kernels logs -f` streams live logs over SSE (2.2.3). `kernels push --no-run` saves a version without executing (2.2.5). `competitions submit --wait [secs]` blocks until scored (2.2.5). Changelog [verified].
- 2.2.5 behavior changes that matter: `competitions submit` now exits non-zero on upload failure; uploads abort on any failed file instead of skipping; `datasets/kernels delete` reject version numbers. [verified, changelog]

### Push a script as a GPU/TPU kernel (the core recipe)

`kaggle kernels init -p <dir>` writes a template `kernel-metadata.json`. Fields [verified, https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/docs/kernels_metadata.md]:

```json
{
  "id": "<user>/comp-exp-017",
  "title": "comp exp 017",
  "code_file": "train.py",
  "language": "python",
  "kernel_type": "script",
  "is_private": true,
  "enable_gpu": true,
  "enable_internet": false,
  "machine_shape": "NvidiaTeslaT4",
  "dataset_sources": ["<user>/comp-features-v3"],
  "competition_sources": ["<competition-slug>"],
  "kernel_sources": [],
  "model_sources": []
}
```

- `is_private` defaults to `true`; `enable_gpu` and `enable_internet` default to `false` [verified]. Do not rely on defaults; always write them explicitly and lint them (see guards).
- `kaggle kernels push -p <dir> [--accelerator NvidiaTeslaT4] [-t <seconds>] [--no-run]` creates/updates and RUNS the kernel [verified, local `--help`]. `-t` caps runtime (the global max is not exceeded).
- Accelerator IDs (as of Sep 2026 per the docs page): NvidiaTeslaT4 (T4 x2, default GPU), NvidiaTeslaA100, NvidiaL4, NvidiaL4X1, NvidiaH100, NvidiaRtxPro6000, TpuV5E8, TpuV6E8; "some are limited to participants of specific competitions, some to admins" [verified, https://github.com/Kaggle/kaggle-cli/blob/main/docs/kernels.md]. P100 is **retired**: the CLI accepts `NvidiaTeslaP100` but warns that a replacement runs instead [verified, local `push --help`]. So the user's "T4x2 / P100" assumption should be updated: T4x2 is the default free GPU; whether A100/H100/L4 count against the free quota or are free at all is **unverified**, so test with `kaggle quota` after a small run.
- Metadata docs list `machine_shape` for accelerator choice; there is no separate `enable_tpu` field in the docs page [verified]. Push-time `--accelerator` overrides.
- Poll: `kaggle kernels status owner/slug` -> queued/running/complete/error; `kaggle kernels logs owner/slug` (or `-f`) for logs; `kaggle kernels output owner/slug -p <dir> [--file-pattern REGEX]` fetches output files (pattern matches across all pages) [verified]. `kernels files owner/slug --format json` lists outputs without downloading, which lets the harness pull only small artifacts (OOF, metrics) and leave checkpoints remote.
- `kernels pull owner/slug -m` gets code plus metadata; `owner/slug/<version>` pins a version.
- Kaggle Secrets (e.g. for HF tokens) are added in the notebook editor Add-ons, read with `UserSecretsClient().get_secret(label)`; **the CLI cannot manage secrets** [verified, kernels.md]. So an autonomous kernel cannot receive secrets via the CLI; avoid designs that need them.

### Datasets
- `datasets init`, `create -p dir` (**private by default; `-u/--public` makes it public**), `version -p dir -m "msg" [-d delete old]`, `download`, `status`. `-r zip|tar|skip` handles sub-directories; tabular files are converted to CSV unless `-t/--keep-tabular` [verified, local help]. For the harness: always pass `-t` and `-r zip`/`tar`, and never pass `-u`.

### Competitions
- `files`, `download -p dir --unzip`, `submit -f file | -k kernel -v version -m msg [--wait] [--poll-interval]`, `submissions`, `submission <ref>` (status, score, error), `leaderboard -s/-d`, `submission-limits [--json]` (counts and "Remaining today") [verified, local help; submit semantics per https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/docs/competitions.md].
- Read-only checks I ran: `kaggle quota` and `kaggle competitions submission-limits kaggriculture` both work and return structured data (see section 3).
- `kaggle competitions pages <slug> list --content` returns the competition rules/description pages as HTML/markdown [verified, I ran it]. This is how the agent should ingest the **competition-specific rules** at setup, and diff them on later runs.

### Discussions, public notebooks, writeups (question 6)
- `forums topics list [forum] --category competition_write_ups|competitions|datasets|models|forums --sort-by hot|top|new|recent|active|relevance -s <term> --format json` and `forums topics show <id>` (full comment tree) [verified, local help + forums.md https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/docs/forums.md]. Per-competition: `competitions topics list <slug> -s hot`, and `topics show`.
- Public notebooks: `kaggle kernels list --competition <slug> --sort-by voteCount|hotness --kernel-type notebook --format json`, then `kaggle kernels pull owner/slug -p dir` to read code (read, never run blind; run only inside a private Kaggle kernel). Options verified in kernels.md.
- `kaggle search "<terms>" --type notebook,discussion` is a global search [verified, local help].
- Writeups of finished competitions are reachable through `forums topics list --category competition_write_ups` [verified as a filter value; coverage of body text unverified].
- Implication: the research agent needs no scraping and no browser; one CLI with `--format json` covers it.

---

## 2. Notification, polling, rate limits

- **No push notification/webhook found.** I found no kernel-completion webhook or callback in the CLI docs, changelog, or help. Absence of evidence, so **[unverified]**; assume polling.
- The CLI's own `submit --wait` polls starting at 5 s, backing off automatically to a max of 60 s (default), minimum configurable 5 s [verified, local help]. Mirror that: poll kernel status at 30 s for the first 3 min, then back off to 60-120 s, then 300 s for runs expected to take hours. (My recommendation, based on the CLI's own behavior.)
- Rate limits: the changelog says HTTP 429 responses now honor `Retry-After` (2.0.2), transient connection errors are retried (2.2.4), 403/404/429/5xx show next-step hints (2.2.5), and a "dual-layer rate limiter" was added under benchmarks (2.2.0) [verified, changelog]. **Numeric limits for the main API are not documented anywhere I could read** [unverified]. Design: one global token-bucket for all Kaggle calls (e.g. <= 1 request/s sustained), respect `Retry-After`, exponential backoff with jitter. Poll status with a single `kernels list --mine --format json` call rather than N status calls when running many jobs, if the list returns status (check; unverified).
- The MCP server and CLI are different transports to the same API; polling over either is equivalent.

---

## 3. Quotas and limits

Measured on this account today [verified, `kaggle quota` run locally]:
- GPU: 30.00 h total, 0 used; TPU: 20.00 h total, 0 used; `refreshAt 2026-11-28T00:00:00Z` (a Saturday 00:00 UTC; consistent with "weekly, resets Saturday midnight UTC" in https://www3.nd.edu/~dchiang/teaching/nlp/2023/kaggle.html [unverified]). The quota is **machine-readable** via `kaggle quota --format json`, so the harness does not have to model it blindly.
- NVIDIA says users get a limited 30 h/week accelerator allowance, editing without an accelerator does not use it, and a GPU is used only when a version is saved and run top to bottom ([verified] https://developer.nvidia.com/blog/how-kaggle-makes-gpus-accessible-to-5-million-data-scientists/; old article mentions P100, so hardware is dated).
- Session max: 12 h for CPU/GPU, 9 h for TPU [unverified: secondary, https://dev.to and Packt snippets; the CLI itself says `--wait` default is "12 hours, the maximum notebook runtime", which supports 12 h for notebooks (verified, local help)]. The user's "9-hour limit" most likely refers to the TPU session cap and older Kaggle docs; **check the editor's limits panel manually**.
- Interactive sessions with an accelerator count against quota even when idle [unverified: ND course page]. Therefore the harness should only use `kernels push` (batch "Save & Run All" style), never interactive sessions.
- Concurrent sessions: **unverified, not found**. Historically about 2 GPU and 10 CPU sessions per user (my background knowledge, not sourced). The harness should read the failure message and treat it as a capacity-limited resource: default max 2 concurrent GPU jobs across all competitions, and learn empirically.
- RAM/disk: commonly cited 29 GB RAM for GPU notebooks and 20 GB persistent `/kaggle/working` [unverified: https://medium.com/@fareedkhandev/kaggles-new-29gb-ram-gpus-the-power-you-need-absolutely-free-b458c3c501ba snippet]. Design the job spec so artifacts under ~15 GB of `/kaggle/working` and verify at runtime with `df`.
- Quota accounting for harness: **30 h GPU/week is the binding constraint for 2-3 simultaneous competitions** (about 10-15 GPU-h each). The budgeter should allocate hours per competition per week, using `kaggle quota` as ground truth and an internal ledger (start time x accelerator multiplier) as the forecast. Note a T4x2 job may be billed as 1x or 2x; **measure it** by diffing `kaggle quota` before and after a known 5-minute test run.
- Internet: off by default [verified, kernels_metadata.md]. See section 4 for code competitions.

---

## 4. Code competitions

What I could confirm [verified from the local CLI]: `kaggle competitions submit <slug> -k <kernel> -v <version> -f <output file name> -m "msg" --wait` submits a **notebook version** to a code competition, and `-f` is "the name of the output file produced by a kernel (for code competitions)".

What is **[unverified]** (secondary only):
- In code competitions you cannot upload predictions directly; submissions come from a Kaggle Notebook (https://towardsdatascience.com/easy-kaggle-offline-submission-with-chaining-kernels-30bba5ea5c4d snippet).
- The saved notebook version must have internet disabled, otherwise Kaggle rejects the submission and tells you to save a new version with internet off (https://forums.fast.ai/t/kaggle-competition-prohibiting-internet-use-cant-use-fastai-v2/79377 snippet).
- Offline package install pattern: download wheels with `pip download` on a machine with internet, upload as a dataset, then `pip install --no-index --find-links=/kaggle/input/<ds> pkg` (https://codegive.com/blog/kaggle_pip_install_without_internet.php snippet).
- Scoring rerun: Kaggle reruns the notebook against a hidden test set; the rerun's limits (runtime, hardware, whether internet is off) are set per competition in the "Code Requirements" part of the rules [unverified; general knowledge]. The kernel must therefore be deterministic, write the submission file at the standard path, and not depend on interactive state.

Harness consequences:
- Keep two kernel templates per code competition: (a) **dev/train** (internet may be on for installs/model downloads, if the competition allows) and (b) **submit/inference** (internet off, all weights and wheels attached from private datasets, produces submission file). Build (b) automatically from (a)'s artifacts.
- Model/wheel packaging: write a `packager` job that on an internet-enabled kernel runs `pip download -d wheels ...` (matching Kaggle's Python and CUDA version, which the job should print via `python -V` first), stores the HF model snapshots, then `kaggle datasets create/version` privately.
- Always test the submit-kernel with internet off **and `--no-run`-free full run on a tiny test slice** before spending a scored submission.
- Read `competitions pages <slug> list --content` for "Code Requirements" and "Data" and store the extracted constraints (runtime limit, internet, GPU allowed, file name) in the competition's config.

---

## 5. Official Kaggle MCP server

- Exists: remote server at `https://www.kaggle.com/mcp`, announced at https://www.kaggle.com/blog/kaggles-official-mcp-server and documented at https://www.kaggle.com/docs/mcp. Both pages are JS-rendered, so I could not read tool lists. [unverified: existence confirmed via search snippets only; I got HTTP 404 from curl on both URLs, which is probably bot blocking]
- Per search snippets: covers competitions, datasets, notebooks (manage, start, cancel, get info/output), models, and benchmarks; auth is OAuth 2.0 or token; clients configured for Gemini CLI, Claude Desktop, VS Code, Windsurf; needs `npx mcp-remote` for stdio-only clients. Counts vary by source (~15 tools per a PyPI comparison table, 57 per a Medium article) [unverified, secondary and self-reported: https://pypi.org/project/kaggle-mcp-server/ and https://github.com/Galaxy-Dawn/kaggle-mcp].
- Community rival README (self-reported) claims the official server lacks discussion tools, dataset creation, and file upload. But the **CLI now has `forums` and `search`**, so for the harness this gap is closed by the CLI.
- Decision: **do not depend on MCP**. The CLI 2.2.5 is a superset for autonomous loops (JSON output, `--wait`, logs, quota, submission-limits). MCP adds an OAuth-scoped, remote, interactive path that is useful for the human's chat, but it complicates a headless Rust daemon and inflates the agents' context with tool schemas (the exact pollution the user wants to avoid). Use the CLI behind a thin Rust wrapper that exposes a few tightly typed operations to the agents.

---

## 6. Rules and safety

### Rules (from the actual rules text of a live competition, read via `kaggle competitions pages <slug> list --content`) [verified, primary]
- Standard template: max team size 5; **max 5 submissions/day** and **2 final submissions** for judging (competition-specific; this particular competition's `submission-limits` showed "Remaining today: 100", so limits are per competition and must be read each time); **one account per person: "you cannot enter or submit from multiple accounts"**.
- **External data/models** are allowed unless the Host prohibits them, but must be publicly available and "reasonably accessible to all" at "minimal cost".
- **AMLT clause:** participants may use automated ML tools to create submissions provided they hold an appropriate license. This is the only automation-related text in the template. There is **no explicit clause about LLM agents/AI coding assistants** in the template I read. Per-competition rules can add restrictions (e.g. host-specific "no external LLM APIs"), so the harness must parse them per competition. [verified for the template; Kaggle site-wide AI policy beyond the template is **unverified**]
- NVIDIA reports a team winning the March 2026 Playground S6E3 with multiple LLM agents (including Claude Opus 4.6) in a human-in-the-loop workflow: 850 experiments, a four-level stack of 150 models. https://developer.nvidia.com/blog/winning-a-kaggle-competition-with-generative-ai-assisted-coding/ [verified as a vendor writeup, self-reported results]. It shows agent workflows are accepted in practice, and the workflow (save OOF + test preds per experiment, hill climb/stack at the end) matches what we want.
- **Winner obligations** (same text): winners license the submission and source code under CC-BY 4.0 / an OSI license, may be required to supply a methodology description sufficient to **reproduce** the result with a code repository and detailed instructions, and may be asked to present on a call. [verified]
- **Competition Data security:** you must use reasonable measures to prevent non-participants accessing Competition Data and may not redistribute it. [verified]. Consequence: intermediate datasets derived from competition data must stay **private** (never `-u`).
- **Private code/data sharing outside teams** is prohibited in many Kaggle/other-platform rules (the sentence "Privately sharing code or data outside of teams is not permitted. It's okay to share code if made available to all participants on the forums" appears on a mirrored rules page, https://www.herox.com/SETIBreakthroughListen) **[unverified for Kaggle's current text; the template I read has no such clause]**. Practical rule: a **public notebook/dataset/comment containing competition-derived code or data during a competition counts as sharing and can lead to problems** (it can also leak solutions to rivals). Treat any public action as forbidden unless the human approves.

### Daily-limit facts
- Read it, don't assume: `kaggle competitions submission-limits <slug> --json` [verified command]. Only the `--json` fields are unverified (I did not print JSON).

### Guards the harness MUST enforce (see list at end)

### Token storage
- Auth methods [verified, https://raw.githubusercontent.com/Kaggle/kaggle-cli/main/docs/README.md]: `kaggle auth login` (OAuth in browser), `KAGGLE_API_TOKEN` env var, `~/.kaggle/access_token`, legacy `~/.kaggle/kaggle.json`. The user's machine currently has **both** `access_token` and `kaggle.json` with mode 600 [verified, `ls -l`]; `kaggle config view` reports `auth_method: ACCESS_TOKEN`.
- Recommendation: store the token in the OS keyring (libsecret via the Rust `keyring` crate), never in the repo, never in the agents' environment. The Rust supervisor injects `KAGGLE_API_TOKEN` only into the `kaggle` subprocess it spawns, with a scrubbed environment, and the agents (Claude) never see it or the CLI directly. Block any agent tool that can `cat ~/.kaggle/*` or `env`. Remove the legacy `kaggle.json` if unused (precedence between the two files is **unverified**). Use a read-only/limited-scope token if Kaggle offers one (**unverified**).
- Note: kernels run with the user's identity; a kernel could in principle read the user's secrets only if added via the editor, which the CLI can't do. Good: nothing to leak from there.

---

## 7. Near-zero local storage

Feasible with the CLI:
1. Competition data stays remote: attach via `competition_sources` (appears under `/kaggle/input/<slug>`); never `competitions download` except a tiny sample (`-f <one small file>`), if needed for 4 GB-GPU smoke tests.
2. Intermediate artifacts (features, OOF, test preds, checkpoints) are written to `/kaggle/working` by a kernel; on success the harness **promotes** the needed ones into a private dataset. Option A: the next kernel attaches the previous **kernel's output** via `kernel_sources` (no download at all; verified field exists). Option B: a tiny "publisher" step downloads selected files via `kernels output --file-pattern` and `datasets version` them. Prefer A to avoid the round-trip, B for artifacts that must outlive kernel versions.
3. Local cache only: `metrics.json`, OOF predictions (a few MB per model, needed for blend decisions), logs tail, and the experiment ledger. Everything else is a pointer (`kernel ref + version + file path`).
4. Cleanup: `kaggle datasets version -d` deletes old versions; `kernels delete` is destructive and must be human-gated.
5. Dataset versioning is the experiment store: one private dataset per competition `<user>/<comp>-artifacts`, with subfolders per experiment id. Check dataset size/file limits (**unverified**; commonly cited ~100 GB per dataset, 20 GB per file; not sourced).

---

## Implications for Kaggle-harness

### Job-runner design (Rust daemon "kjobs")

**Principle:** agents never touch the Kaggle CLI. They call a small typed API: `submit_job(spec)`, `job_status(id)`, `collect(id)`, `request_final_submission(...)`. The runner owns credentials, quotas, and guards, so no agent drift or prompt can burn quota or publish anything.

1. **JobSpec (typed, validated):** competition, experiment id, code files, accelerator, internet flag, dataset/model/kernel sources, max_runtime, expected outputs, "purpose" (smoke | train | package | inference-check | scored). The runner generates `kernel-metadata.json` itself (agents never write it), always `is_private:true`, explicit `enable_internet`, explicit `machine_shape`, and pins `-t` to min(spec, remaining budget).
2. **Submit:** stage to a temp dir -> lint -> `kaggle kernels push -p dir --accelerator X -t N` -> record `{kernel ref, version, t0, accelerator, est. GPU-h}` in a local SQLite ledger (WAL). Idempotency key per spec hash so restarts never double-push.
3. **Track:** one poller task, global token-bucket, 30 s -> 60 -> 300 s backoff per job, single `kernels list --mine --format json` sweep where possible; honor 429 `Retry-After`. States: queued, running, complete, error, cancelled, lost (no heartbeat expectation breach). `kernels logs` tail stored (last ~200 lines) for failure triage.
4. **Wake-on-complete:** no webhook, so the poller IS the notifier. On terminal state it (a) fetches `kernels files --format json`, (b) downloads only whitelisted small outputs (`metrics.json`, `oof*.npy` under a size cap, `submission.csv` header), (c) writes a compact **result card** (score, CV, runtime, failure class, 20-line log tail) and (d) enqueues a wake event into the owning competition's orchestrator, which starts a short-lived agent turn seeded **only with the objective + result card**. Goal text and the leaderboard state are re-injected at every wake; this is the anti-drift hook.
5. **Collect:** promote artifacts into the private `artifacts` dataset or chain via `kernel_sources`; update local ledger of OOF paths for the blender.
6. **Quota accounting:** weekly budget per competition (e.g. 10/10/10 of 30 GPU-h, reallocated by marginal gain). Before each GPU push: `kaggle quota --format json`; reserve `max_runtime x multiplier`; refuse if reserve + safety margin (10%) exceeds remaining or the competition's slice. After completion reconcile ledger vs `kaggle quota` and learn the real multiplier (T4x2 billing). Reset time read from `refreshAt`. A concurrency semaphore (default 2 GPU, tunable) prevents pushes the platform would reject.
7. **Resilience:** kernels cannot be resumed after the 12 h cap, so job templates must checkpoint to `/kaggle/working` and write partial results early; the planner prefers 1-4 h jobs over a single 10 h job, which also gives faster feedback and fewer lost hours.
8. **Scored submissions:** a separate path. Steps: (i) offline-inference kernel check (internet off, full dry-run on a sample) must have passed for this exact kernel version; (ii) `submission-limits --json` shows remaining >= 1; (iii) per-day self-imposed cap (e.g. keep >= 1 spare of N), per-competition; (iv) human approval or a pre-approved policy from the UI for each scored submit near the deadline; (v) `submit --wait`, record score and tie it to a CV/LB ledger. For final-submission selection (2 allowed), the UI requires explicit human confirmation.

### Safety-guard list (hard-coded in the Rust runner, not in prompts)

1. **Private-only invariant:** reject any `kernel-metadata.json` with `is_private != true`; never pass `-u/--public` to `datasets create`, models, or anything; deny the subcommands that change visibility. A post-push verification step reads back kernel/dataset visibility and alarms/deletes-to-private on mismatch.
2. **Command allowlist:** agents get no shell access to `kaggle`; the runner exposes only: kernels push/status/logs/files/output/pull/list, datasets create/version/download (private), competitions files/download(sample)/submissions/submission-limits/leaderboard/topics/pages, quota, forums, search. Denylist: `kernels delete`, `datasets delete`, `models delete`, `competitions create/launch/settings/host-add/solution`, `auth revoke`, `config set`, any `--public`.
3. **Submission governor:** token-bucket per competition tied to `submission-limits`; never exceed `daily_cap - reserve`; only pre-validated artifacts (schema/row-count/ID-set/NaN checks against sample_submission) can be submitted; dedupe by file hash to avoid duplicate-score burns; no submit in the last N hours before a day-rollover unless approved; final-two selection is human-gated. Parse `-m` message to include experiment id for traceability.
4. **Quota governor:** the weekly GPU/TPU budget described above; refuse pushes that would drop below a reserve, and cap per-job `-t`.
5. **Rules gate:** at competition onboarding, fetch the rules (`competitions pages ... --content`), extract (max subs/day, internet, external data, LLM/tool restrictions, team size, code-competition limits) into a config the human approves once; re-fetch daily and alert on diff. If rules prohibit AI assistance or external model APIs, the runner blocks start-up for that competition.
6. **No leakage channels:** no public notebooks/datasets, no forum posting, no `kaggle kernels topics` writes, no outbound internet from kernels unless `enable_internet` is explicitly approved for that job type (allowed for the packaging job only, and only if the competition allows). Posting to the forums is always a human action.
7. **Competition data hygiene:** never write competition data into public places or non-Kaggle storage; local caches are small, in a private directory, with a size cap.
8. **Token isolation:** keyring storage, injected only into the runner's subprocess; scrubbed env; redact tokens from all logs and agent-visible output; no agent file-tool access to `~/.kaggle`.
9. **One account:** the runner is bound to the user's single account; it refuses to be configured with a second one (rules forbid multi-account entry).
10. **Destructive-op approvals:** deleting kernels/datasets/versions requires UI approval; `datasets version -d` (delete old versions) only on harness-owned artifact datasets.
11. **Reproducibility log:** every scored submission records the kernel ref/version, code hash, data/model dataset versions, seeds, and package versions so winners' obligations (reproducible code repo and write-up) can be met without archaeology.
12. **Crash-safe state:** SQLite ledger with fsync; a restart reconciles with `kernels list` and `kaggle quota` before issuing any new push or submit.

---

## Items to verify manually (could not read)

- Official notebook limits page https://www.kaggle.com/docs/notebooks: concurrent sessions, RAM/disk, 9 h vs 12 h, how quota is counted for T4x2 and for A100/H100/L4.
- Code-competition docs (https://www.kaggle.com/docs/competitions): rerun time limits, internet rules at rerun, hardware.
- Official MCP tool list https://www.kaggle.com/docs/mcp.
- Whether a kernel-completion webhook exists; numeric API rate limits.
- Whether Kaggle has a site-wide policy on AI agents beyond the per-competition rules; whether the "private sharing" clause is in the current Kaggle rules/FAQ.
- `kernels list --mine --format json` includes status for batch polling; JSON fields of `submission-limits --json`.

---

## Code-competition limits (from CLI)

Read 2026-11-28 with `kaggle competitions pages <comp> list <comp> --content` (the competition name must be given twice; with only one it silently falls back to the configured default competition). All rows [verified] from the "Code Requirements", "Upgraded ..." and "rules" pages. They are per-competition, so the harness must parse the Code Requirements page of each competition rather than assume one limit.

| Competition | CPU notebook | GPU notebook | Internet at rerun | Hardware at rerun / notes |
|---|---|---|---|---|
| AIMO Progress Prize 3 (ended Apr 2026) | <= 9 h | <= 5 h | disabled | H100 pool, usable only by notebooks attached to this competition, internet off. Private set is run twice; score is penalized accuracy. Runtime is obfuscated (+/- up to 30 min). |
| ARC Prize 2025 | <= 12 h | <= 12 h | disabled | L4x4 (96 GB) pool, competition-only, consumes GPU quota at 2x the T4x2/P100 rate (may rise). Obfuscation about 10 min. |
| RSNA Intracranial Aneurysm (2025) | <= 12 h | <= 12 h | disabled | Page names no hardware. The 2nd-place writeup says it ran on 2x T4 in about 9 h (`kaggle competitions topics show 611867`). |
| BirdCLEF 2026 | <= 90 min | disabled (a GPU notebook gets 1 min) | disabled | CPU-only inference, so any GPU work happens before submission. |
| NVIDIA Nemotron Reasoning (2026) | n/a | n/a | n/a | Not a notebook rerun. You submit a `submission.zip` with a LoRA adapter (rank <= 32) for Nemotron-3-Nano-30B. The host scores it with vLLM at fixed settings (temperature 0, max_tokens 7680, max_model_len 8192). Training compute is the participant's own; the host offers Google Cloud G4 (RTX PRO 6000 Blackwell). |
| NeuroGolf 2026 | n/a | n/a | n/a | Submit a zip of up to 400 ONNX files, each <= 1.44 MB, static shapes, `Loop/Scan/NonZero/Unique/Script/Function` banned. Score `max(1, 25 - ln(cost))` per task. |

Findings:
- **9 h vs 12 h resolved:** it is not one number. 12 h CPU/GPU is the common default (ARC 2025, RSNA aneurysm), but AIMO3 set CPU 9 h and GPU 5 h, and BirdCLEF 2026 set CPU 90 min with no GPU. The harness needs a per-competition limits record, parsed from the Code Requirements page at competition start.
- **Internet:** disabled at rerun in all four notebook competitions. Freely and publicly available external data and pretrained models are allowed in all four. Weights and dependencies must therefore be uploaded as Kaggle datasets or models beforehand.
- **Special hardware pools** (AIMO3 H100, ARC L4x4) are restricted to competition notebooks; using them elsewhere risks moderation action (account ban). The harness must never route non-competition jobs there.
- **Submission API and file names** differ (`submission.json` for ARC 2025, `submission.csv` for RSNA and BirdCLEF, API-generated for AIMO3). Read them from the page.
- **AI / LLM assistance rules:** none of the five rules pages restricts using coding assistants. They contain a generic "Automated Machine Learning Tools" clause that permits AMLTs with a valid license, and a clause that external data and models must be "reasonably accessible to all" at "minimal cost" (a small LLM subscription is given as acceptable). AIMO3 is stricter: any LLM used at runtime must be open-weight and released before 15 Mar 2026, commercial LLMs may be used offline to generate data, winners must publish models/data and list licenses, and the host disqualified rule violators after the fact (`kaggle competitions topics show 702188`). Hand labeling of test data is banned, and private code/data sharing outside a team is banned (public sharing on the forum is allowed). The last clause matters for any multi-agent design that shares artifacts across competitions or accounts.
- **Observed enforcement:** one BirdCLEF 2026 participant's fully automated Claude Code solver (human approval required for each submission) finished 101st and is titled "Got Removed from Competition"; the post does not say why (`kaggle competitions topics show 704391`). Treat automation visibility as a compliance risk and keep the human submit-approval gate.
