# Champion access for exact-objective workers

Status: implemented (2026-11-29; see "Implementation status" at the end). The champion carrier
(a private dataset per workspace, see "Carrier") followed on 2026-11-30. Scope:
`scorer = ExactObjective` (gq).

## Problem

Workers know each task champion's cost but never its bytes. Locally, `artifacts/` and the bank
are hidden. In the build kernel, nothing is attached (`push_build`: "no kernel sources at all").
So every "improve the champion" idea (gq e0002, e0006, e0007, e0009) ended with the worker copying
the reference `sample_submission`, which can never promote. Each one cost a worker session plus a
build kernel and a verify kernel.

## Decisions

1. **One resolver, two consumers.** `objective::champion_access(ws, comp, task)` decides, in Rust,
   whether a task's champion may be exposed and where its bytes are. It returns either
   `ChampionAccess { rec, local_zip, attach }` or a `why_not` string. The local view, the build
   kernel config and the brief all use it. Nothing else decides exposure.
2. **Exposure gate (code, not prompt).** A champion is exposable only when:
   - its bank row is `Verified`;
   - its licence is in `EXPOSABLE_LICENCES = ["own", "kaggle-default (Apache-2.0)"]`;
   - for `kind == "public"`, `provenance::ideas_only(comp)` is false.

   A stated licence outside the list means `why_not = "licence <x>: bytes not exposed"`.
3. **Never attach a kernel whose source holds secrets.** Verify, ingest and re-verify kernel
   scripts embed audit salts in `HK_CONFIG`. I checked `jobs/_ingest/ing-051c0617/build/main.py`
   and it holds `public_salts`. The build child can read all of `/kaggle/input`. Kaggle renders
   script kernels via `__script__.ipynb` → `__results__.html`, and we can't rule out that an
   attached kernel's input contains that rendered source. So **assume an attached kernel exposes
   its source.**

   A build kernel may attach only:
   - (a) our own *build* kernels, matching `^<user>/hk-<slug>-e\d{4,}-build$`;
   - (b) the champion's original public notebook;
   - (c) this workspace's champion carrier dataset `<user>/hk-<slug>-champions` (no other
     dataset, even an allowlisted one).

   This is enforced by a new `kjobs::check_build_sources`, called from `push_build`. A bank path
   that points at an ingest kernel (gq invsqrt and dqi: `hk-gq-ing-051c0617`) is mapped back to
   its `public_ref` with `@extract`.
4. **Find by sha, don't re-implement `extract()`.** The build kernel has no evaluator, by design.
   We already know the sha we want, so the build cell searches the attached output for any staging
   whose task sha, computed with the layout globs it already uses (`task_files` + `_sha_files`),
   equals the bank sha. It checks three stagings:
   - loose layout at any depth (≤ 6);
   - each `*.zip`, unpacked safely into a temp dir;
   - flat dfthcsos files staged into `dfthcsos/`.

   It needs no ambiguity rules and no evaluator, and a wrong match is impossible. This is about 60
   lines in `build_cell.py`, sharing nothing with `objective_tool.py`.
5. **Local view: a harness-owned read-only bind, keyed by sha, outside `work/`.** The files go in
   `<ws>/champion_view/<task>/<sha12>/`, which holds the task's files plus `champion.json`. That
   path is pushed to `spec.readonly`, the same pattern as the data mirror. bwrap ro-bind plus
   Edit/Write deny rules mean the worker can't modify it. A copy in the writable `_sample/` was
   rejected (see the end of this doc).
   - The view is extracted only from a local zip that already exists: `artifact_store(task, sha)`,
     or a local `rec.path`. Nothing is ever downloaded.
   - The bytes are sha-checked by a new light tool command `unpack ZIP TASK DEST`, which runs
     `safe_unzip` then `task_sha`.
   - Size cap: extracted bytes ≤ `limits.local.artifact_mb` (100 MB) per task, and ≤ 300 MB for
     all views together.
   - A view is built for every task whose champion is exposable and has a local copy, not just the
     target task. `_sample/hk_config.json` is shared by concurrent workers, so a map keyed by task
     can't be broken by another experiment's install. Views are built once per sha (cached).
6. **Kernel: the build cell resolves the champion before `build()` and passes only a path.**
   `build_config` gains `champion: {task, sha256, owner, slug, file | "@extract", info}`. The cell
   resolves and sha-checks it into `priv/champion/<task>/`, a temp dir that is not in
   `/kaggle/working` and so is never re-published, then marks it read-only. The child config gets
   `champions: {task: {dir, info}}` and nothing else. The parent `HK_CONFIG` still holds no salt
   except the score salt, no fallback and no evaluator.
   - A failed resolution does not fail the build. The child sees
     `champions[task] = {dir: null, why}`, and `HK_RESULT.champion_used = {task, sha256, ok, why}`
     is recorded.
7. **Identical bytes count as "no change", detected before verification.** In `collect_build`,
   candidates whose sha equals the current champion's, or any `Verified` bank row for the task, are
   dropped from verification and listed as `known`.
   - If every candidate is known: on the first occurrence, with a resumable session and debug
     rounds left, the worker is resumed with a debug round saying "your build reproduced banked
     artifact <sha12> (<label>): nothing to verify." Otherwise the experiment is committed as
     `Scored`, `champion=false`, `banked=false`, `holdout=overall_now`, with card
     `no_change: true` and event `build_no_change`. No verify kernel is spent.
   - Promotion is not at risk either way. An identical artifact stops at the smoke gate
     (`cost < 1.02 × champion smoke` fails), and a near-copy stops at the full gate (`min_rel_gain`).
     Promotion only ever comes from verification with fresh audit salts.
   - `run_local.py` warns locally when a candidate's sha equals `champion.json`'s.
8. **Attribution follows derivation.** If the build attached a public champion, the experiment's
   bank rows keep `licence = "own"` and get
   `attribution = {"derived_from": <champion attribution>, "champion_sha": ...}`. The harness
   can't prove the bytes were unused, so it attributes conservatively.

   Attribution chains: a later build on a derived champion copies `derived_from` forward, so the
   writeup and `NOTICE` always reach the public origin. The exposure gate keeps testing the row's
   own licence, plus the licence of every `derived_from` entry.
9. **Lineage source code: point at it, don't copy it.**
   - **Own-experiment champion:** `work/<exp>/solution.py` is already readable (and writable) by
     workers. `champion.json` names it, and also records `solution_matches_build`: the sha of that
     file compared with the new `ObjMeta.solution_sha` stored at `push_build`. This tells the
     worker whether the file still matches what produced the bytes.
   - **Public champion:** `champion.json` and the brief point at `kaggle_read {kind: kernel, ref}`,
     which already serves the pulled notebook code to workers.
10. **Staleness is recorded, not prevented.** The build pins the champion sha it was given. A
    promotion mid-build doesn't matter for correctness, because `kaggle_verify_cfg` and `finish`
    compare against the champion at their own time. `ObjMeta.champion_base = {task, sha256,
    label}` is stored at `push_build` and confirmed or failed from `champion_used` at
    `collect_build`. The card shows "built on <sha12>" and, if it changed, "now <sha12>".

## Brief (objstep.rs `objective_brief`)

A new `CHAMPION` block, written from `champion_access`:

- When exposable:
  > CHAMPION (`{task}`): {label}, cost {cost:.6e}, sha {sha12}. Its files are read-only at
  > `hk.champion_path("{task}")` locally and in the build kernel. Improving it is the default
  > starting point; copying it unchanged is detected by sha and recorded as no change.
  > Source: `{exp}/solution.py` | `kaggle_read kernel {public_ref}`.
- When the bytes are only on Kaggle (too large, or no local copy), add:
  > locally unavailable ({why}); available inside `build()`.
- When not exposable:
  > CHAMPION bytes not available: {why}.

`PARENT: none` changes to: "none (start from the champion above if available, else from the
reference circuits)". The `dqi.kmb` line is kept.

## Failure modes

| Case | Behaviour |
|---|---|
| Local zip sha ≠ bank sha | No view. `champion.json` (harness-side note) has `why="local copy does not match the bank"`. Event `champion_view_mismatch`. |
| Only on Kaggle / over the size cap | No local view. The kernel path still works. The brief says so. |
| Public author replaced the output | The build cell finds no staging with the sha, so `champion_used.ok=false, why="public output changed"`. The build still runs. `champion_access` then sees a recent failure for that `(task, sha)` in the bank-adjacent `champion_access.jsonl` and stops attaching until a re-verify or ingest re-homes the row. |
| Source kernel re-run | Same sha check. Kaggle `kernel_sources` takes `owner/slug` with no version pin (Kaggle API `kernels_metadata.md`), so the latest output is what attaches. The sha check is mandatory. |
| Champion promoted mid-build | Correct by construction (decision 10). The card shows the base drift. |
| Large dqi (~76 MB) | Kaggle: fine (temp-dir extraction, seconds). Local: under the 100 MB cap, extracted once per sha. The cap is checked on bytes before writing. |
| Multiple target tasks | Experiments are single-task today. The config and kit are maps keyed by task, so more tasks are only a loop. |
| Champion is the reference | `why_not="the reference is champion: hk.comp_path('sample_submission', ...)"`. |
| Champion revoked or voided while a worker runs | The view stays (keyed by sha) until GC. The verify comparison uses the current champion. |
| Attached public output contains `sample_submission/` + `verifiers/` | `find_comp_dir` in the build cell could pick the public dir as the competition data (an author-controlled input). Fix: config `source_slugs` are skipped by `find_comp_dir`, and the competition mount (`/kaggle/input/<comp>` or `/kaggle/input/competitions/<comp>`) is preferred. The verify kernel's `EV.find_comp_dir` has the same exposure during ingest: give it the same skip list. |
| View GC | At each `install_sample`, keep the current champion sha per task plus any `champion_base` of an in-flight experiment. Delete the rest. |

## Implementation plan

**crates/harnessd/src/objective.rs**
- `pub const EXPOSABLE_LICENCES: &[&str]`
- `pub struct ChampionAttach { task, sha256, owner, slug, file /* zip path or "@extract" */, public: bool }`
- `pub struct ChampionAccess { rec: TaskBankRec, local_zip: Option<PathBuf>, attach: Option<ChampionAttach>, why_local: Option<String>, why_kernel: Option<String> }`
- `pub fn champion_access(ws, comp, task) -> Result<Result<ChampionAccess, String>>`: applies the gate. Attach mapping:
  - `kaggle:<own build>:hk_artifacts/<zip>` stays as is;
  - any other own kernel, or `@extract`, maps to `public_ref:@extract`;
  - `local_only` means no attach.
- `pub fn champion_view_dir(ws) -> PathBuf` (`<ws>/champion_view`)
- `pub async fn install_champion_views(ws, comp) -> Result<BTreeMap<String, Value>>`: per task, cached extraction via `run_tool(["unpack", ..])`, writes `champion.json`, runs GC, and returns `{task: {dir, info}}` or `{dir: null, why}`.
- `fn champion_info_public(rec) -> Value`: `{sha256, cost_score, cost_audit_worst, source, licence, attribution, files, bytes, solution, solution_matches_build}`. Never salts or salt ids.

**crates/harnessd/src/kjobs.rs**
- `pub fn check_build_sources(spec, competition, allowed, user, slug, public) -> Result<()>`: own refs must match the build-slug regex. Refuses `-verify`, `-ing-`, `-reverify-`, `-pkg` and so on. Public refs must be in `public`. Then calls `check_sources_harness`.

**crates/harnessd/src/objstep.rs**
- `install_sample` becomes `async`. It calls `obj::install_champion_views` and adds the result to `hk_config.json` as `champions`. `worker_phase` awaits it.
- `worker_loop`: `spec.readonly.push(obj::champion_view_dir(ws))` when it exists.
- `objective_brief`: the `CHAMPION` block and the new `PARENT` text, via `champion_access`.
- `push_build`: `champion_access(..).attach` goes into `kernel::assemble_build(.., Some(&attach))` and `kernel_sources = [attach ref]`. Use `check_build_sources`, either in a build variant of `harness_spec` or by passing a flag. Store `ObjMeta.champion_base` and `solution_sha`.
- `collect_build`:
  - read `res.champion_used` into `champion_base.ok` / `why`;
  - append a `champion_access.jsonl` row on failure;
  - partition known shas, then either go to the no-change path (debug round once, else commit) or verify only new candidates.
- `finish`: the `place` closure sets `attribution.derived_from` (chained) when `champion_base` is public, or itself derived, and ok. The card adds `champion_base`.

**crates/harnessd/src/model.rs**
- `ObjMeta`: `champion_base: Option<Value>`, `solution_sha: Option<String>`, `known: Vec<BuildCand>` (all serde default).

**crates/harnessd/src/kernel.rs**
- `build_config(comp, exp, task, champ: Option<&ChampionAttach>)`: adds `champion` (with `info` from `champion_info_public`) and `source_slugs`.
- `assemble_build` gains the same parameter.

**crates/harnessd/src/limits.rs**
- `JobClass::of_tool`: `"unpack"` maps to `Hash` (light).

**kit/build_cell.py**
- `_find_champion(spec) -> (dir|None, why)`:
  - own build source: walk `hk_artifacts/manifest.json`, then exp match, `zip_sha256`, `safe_unzip`, task sha;
  - `@extract`: find by sha over the stagings in decision 4. Depth ≤ 6, zips ≤ 2 GB, skip `__MACOSX`.
- `_run`: resolve before `budget` is computed. Write `champions` into the child config, `chmod -R a-w`, and add `res["champion_used"]` and `man["champion_used"]`.
- `find_comp_dir`: skip `source_slugs` and prefer the competition mount.

**kit/hk_kit.py**
- `champion_path(task, *parts)`: from `_CFG["champions"][task]["dir"]`. A relative path resolves against the kit dir locally. Raises `RuntimeError(why)` when `dir` is null or the key is missing.
- `champion_info(task)`: a copy of `info`, or `{"available": False, "why": ...}`.

**kit/objective_tool.py**
- `unpack ZIP TASK DEST`: `safe_unzip` into `DEST.part`, `task_sha`, keep only that task's files, rename to `DEST`, print `{sha256, files, bytes}`.

**kit/run_local_objective.py**
- Warn when a candidate's sha equals `hk.champion_info(task)["sha256"]`.

## Tests

Rust:
- `champion_access_gate`: own row exposable. Public with the default licence exposable. Public with a stated other licence gives `why`. `ideas_only` comp gives `why`. Reference champion gives `why`. `local_only` gives no attach.
- `champion_access_maps_ingest_paths_to_public_extract`: a row on `hk-x-ing-…` attaches `public_ref:@extract`, never the ingest kernel.
- `check_build_sources_refuses_secret_kernels`: `-verify`, `-ing-`, `-reverify-`, and a stranger's kernel are refused. `hk-x-e0001-build` and the declared public ref are accepted.
- `install_champion_views_copies_and_checks_sha` (fake evaluator plus fake tool python): a match gives a view and a `champion.json` without salt ids. A local zip whose sha is wrong gives no view and a `why`. Over the cap gives no view. A cached sha is not re-extracted. GC keeps the in-flight base.
- `worker_spec_readonly_champion_view`: the view is ro-bound, Edit/Write are denied, and Read is not denied (extends the existing `deny_roots` test).
- `build_config_champion_has_no_secrets`: the config holds `champion` and `source_slugs`, and no `audit`, `fallback` or `evaluator`.
- `collect_build_known_sha_is_no_change`: all candidates known means no verify kernel is pushed and the row is `no_change` (or a debug round when resumable). Mixed known and new means only the new ones are verified.
- `finish_attributes_derived_rows`.
- `brief_mentions_champion_path` (each of the three branches).

Python in Rust tests (pattern of `build_kernel_stages_candidates_without_evaluator`):
- `build_kernel_resolves_champion_from_own_build_output`: a fake `input/hk-x-e0001-build/hk_artifacts/{manifest.json,a-c0.zip}`. The solution asserts `hk.champion_path("a")` content, asserts the config has no salt besides the score salt, and copies the champion unchanged. Assert `champion_used.ok` and that the candidate sha equals the champion sha.
- `build_kernel_extracts_public_champion_by_sha`: loose layout, inside a zip, flat dfthcsos. A second, different artifact in the same output is ignored, not treated as ambiguous. A changed output gives `ok=false`, the build still runs, and `hk.champion_path` raises with the why.
- `build_cell_find_comp_dir_skips_sources`: an attached output with `sample_submission/` + `verifiers/` is not chosen.
- `local_kit_champion_path`: `_sample` config with relative and absolute dirs, and the missing case.

Python (`kit/tests/test_objective_tool.py`):
- `unpack`: sha matches `sha`. Unsafe path or symlink refused. Other tasks' files dropped.

## Rejected alternatives

- **Copy into the writable `_sample/champion/`.** The worker could edit it, and stale or mismatched
  copies would then mislead later local checks. Concurrent experiments rewrite `_sample/`.
  Duplicating per experiment wastes home quota.
- **Attach the bank row's kernel as is.** For gq that is the ingest kernel, whose source holds
  audit salts, and the build child reads all inputs.
- **Share `objective_tool.extract()` with the build cell.** It needs the evaluator (not in build
  kernels by design), and its ambiguity rule refuses outputs that hold several variants. Find by
  known sha is simpler and strictly safer.
- **A Kaggle dataset holding champions.** Rejected at first (a new outward action, versioning and
  quota, for no gain over attaching kernels). Reversed on 2026-11-29 when gq's public source
  disappeared: see "Carrier".
- **Download the champion to expose it locally.** Forbidden (local is light). Kaggle-only bytes
  stay Kaggle-only.
- **Rely on the smoke gate alone for copies.** It is correct, but it spends a verify kernel (about
  30 min for invsqrt) per copied champion. The sha check costs nothing.
- **Give the build child the zip and let `hk` unpack it.** It moves sha checking into code the
  agent controls.

## Carrier (implemented 2026-11-30)

**Why.** On 2026-11-29 all three gq champions came from one public notebook
(`ozertuu/google-quantum-ai-vqcc-33-25906-sota-apex`) that then returned 404. Build kernels logged
`champion_attach_failed ... is not attached`, and re-verify and on-demand fetches that relied on
`@extract` from that notebook could no longer work. The surviving bytes were the local zips in
`artifacts/<task>/<sha>.zip` and, for dqi and invsqrt, our ingest kernel's output. That output
may never be attached to agent code, because the ingest script embeds audit salts.

**What.** One PRIVATE Kaggle dataset per exact-objective workspace, `<user>/hk-<slug>-champions`
(`carrier.rs`). It is chosen over a carrier *kernel* because a dataset has no script to leak and
is versioned by Kaggle.

- **Contents, flat:**
  - `<task>-<sha16>.hkz`: the exact bytes of each carried champion's local per-task zip. It is
    not named `.zip` because Kaggle may unpack archives on upload; the kernel side copes with
    that anyway.
  - `manifest.json`: `{kind: "carrier", workspace, competition, entries: [{task, sha256, zip,
    zip_sha256, zip_bytes, source, licence, attribution, derived_from, cost_score}]}`. It never
    holds a salt, a salt id or a harness path (`code_snapshot` is dropped).
- **What is carried:** every task champion (verified, or void during a data-drift re-verify)
  that passes the licence half of the exposure gate (`objective::exposable`; build kernels read
  the whole carrier) and that no build kernel of ours serves. Public rows always qualify, and
  so do local-only rows and rows with a dead path. Own-build champions stay in their build
  output. A champion without a local zip is listed in `not_carried`; nothing is downloaded to
  build the carrier.
- **Staging.** Files are staged by hardlink into `objective/.carrier-stage-*` (mode 700). When a
  link is impossible, the file is copied through `kjobs::local_download("carrier_stage")`, which
  applies the artifact cap, the free-disk floor and the home cap. The stage dir is removed after
  the upload, and leftovers are removed at the next sync.
- **Privacy, enforced in code:**
  - `datasets create` is never given `-u/--public`. This is asserted in
    `Kaggle::dataset_create_private` and refused by `check_allowed`, which also refuses
    `version -d/--delete-old-versions` and `metadata --update` (that one rewrites `isPrivate`).
  - The CLI's reply must say "private Dataset is being created".
  - The `datasets metadata` read-back must say `isPrivate: true`, both before uploading a new
    version and after every version becomes ready. An absent field counts as public.
  - A read-back that is not private sets `safety` in `objective/carrier.json`, emits the
    `carrier_not_private` event, pings the user, and disables the carrier (nothing is pushed or
    attached) until the user fixes it by hand.
- **Readiness.** `datasets status --format json` is polled until the version after the previous
  one is `ready`, and `datasets files` must list every file. Only then are
  `objective/carrier.json` → `entries` (the source of truth) and the bank rows updated.
- **Bank rows.** A carried row gets `carrier = "kaggle-dataset:<user>/hk-<slug>-champions:<file>"`
  and `local_only = false`. A row that leaves the carrier gets `carrier = null`. `path` keeps the
  original origin (provenance), and a re-verify or re-bank keeps both fields.
- **Sync.**
  - `objective::promote` calls `carrier::mark_dirty`, and serve start marks every approved
    exact-objective workspace (paused ones too, but not while the supervisor is held).
  - `carrier::kick` runs at serve start and on every objective tick. It starts one background
    task per workspace, which syncs after a 90 s debounce, so one version holds a batch of
    promotions. It never blocks the loop.
  - Unchanged contents (the same `(task, sha256)` set) push nothing. A failure emits a
    `carrier_sync_failed` event and is retried after 1 min, 5 min, 15 min, 1 h, then every 3 h.
  - `hk objective carrier <slug> [--sync]` shows the state, or syncs now.
- **Consumers prefer the carrier:**
  - `champion_attach` attaches the carrier as a dataset source (`ChampionAttach.dataset`)
    before an own-build output or `@extract`.
  - `push_reverify_kernel` lists a carried row as `{dataset: true, file, zip_sha256}` with the
    carrier in `dataset_sources`.
  - `local_artifact` (submission and probe assembly) uses the local copy first, then
    `datasets download -f <file>` through the local download gate (zip_sha256 checked), and only
    then the kernel path.
- **Kernel side.**
  - In the build cell, `_find_champion` with `dataset: true` finds the carrier mount
    (`/kaggle/input/<slug>`, `/kaggle/input/datasets/<owner>/<slug>`, else a bounded walk) and
    reads the `kind: carrier` manifest. It takes the entry for the task and sha whose file
    matches `zip_sha256`, unzips it safely and checks the task sha. If Kaggle unpacked the file,
    the same sha search as `@extract` finds it.
  - In re-verify kernels, `objective_tool.carrier_artifact` does the same, and also checks the
    harness's `zip_sha256`. When the archive was unpacked, it re-zips into a temp dir.
  - `source_slugs` / `source_refs` include the carrier, so `find_comp_dir` and
    `guard_comp_dir` never take it for competition data.
- **Dead public paths.** The public path is marked dead (`path_dead` on a new bank row, event
  `champion_source_dead`, carrier marked dirty) when either:
  - a build reports that a public notebook's output changed, or that it was not mounted twice;
  - a re-verify kernel skips a public `@extract` row for that reason.

  A dead path is never attached or fetched again.
- **Failure rules.** A carrier resolution failure that is not "not attached" blocks attaching
  the carrier for that `(task, sha)` until the next carrier version. Failures of other sources
  are judged against the bank row, as before.

**Limits.**
- A non-exposable champion (a stated licence other than the defaults, or public bytes under an
  ideas-only policy) is never carried, so its re-verify still depends on its kernel path.
- Previous champions leave the carrier at the next version, so a re-verify of old non-champion
  public rows can still end local-only (user gate).
- A build pushed while a new version is processing mounts whatever Kaggle serves at run time.
  The sha check makes this safe, but the champion may be missing (`ok=false`).

## Implementation status

Implemented as planned, with these deviations (found in the code or the live gq data):

- **dqi has no local view.** The bank's `bytes` is the zip size for ingested rows. gq's dqi
  champion is a 76 MB zip that extracts to 589 MB, so the "Large dqi" row above was wrong:
  dqi is kernel-only. The cap is judged on extracted bytes, read from the zip's central
  directory (`objective::zip_uncompressed_size`, no extraction). The `unpack` tool command also
  takes `--max-bytes` and checks it before writing.
- **The verify kernel's comp-dir fix does not touch the evaluator.** Its sha is pinned, so it
  stays unchanged. `objective_tool.guard_comp_dir` wraps `EV.find_comp_dir` instead: it passes
  the competition mount explicitly, and it refuses a lookup that lands inside an attached kernel
  output. The config keys are `competition`, `comp_markers` and `source_refs`
  (`objective::guard_verify_cfg`). They apply to verify, ingest and re-verify kernels. This also
  closes an older hole: agent build code could write look-alike `verifiers/` into
  `/kaggle/working`, and the verify kernel attaches that output while holding audit salts.
- **`champion_base` is also set when the worker starts** (it holds the champion shown in the view).
  GC therefore keeps a running worker's view, not only views from build or verify. `push_build`
  re-sets it.
- **Attribution is wider.** `derived_from` is set when the base has a public origin and its bytes
  were visible to the worker: kernel `ok`, or a local view. The plan said kernel `ok` only.
- **A "not attached" failure does not block attaching.** This is a Kaggle mount problem, not
  evidence that the bytes are gone. Only "not found" or "mismatch" failures block, until a newer
  bank row re-homes the champion.
- **`check_build_sources` refuses more.** It also refuses datasets, and any `<user>/hk-*` kernel
  that is not a build kernel, even when it is passed as public. If it refuses the champion's
  source, `push_build` builds without the champion (event `champion_attach_refused`) and does not
  fail.
- A cached view is kept even if its local zip is later evicted. `champion.json` facts (for
  example `solution_matches_build`) are refreshed at each install.
- `ObjMeta.no_change_rounds` records the first no-change. Kernel `info` has no `attribution`
  key, only `derived_from` (harness paths such as `code_snapshot` are dropped).
- Flat staging is general: it covers any task whose layout puts every file in one subdirectory
  (dfthcsos in gq). Inside zips the search goes to the same depth (6) as for loose files.

The carrier (see "Carrier") replaced the deferred carrier kernel on 2026-11-30.

Tests: `champion_access_gate`, `champion_access_maps_ingest_paths_to_public_extract`,
`zip_uncompressed_size_reads_the_directory` (objective.rs);
`check_build_sources_refuses_secret_kernels` (kjobs.rs); `worker_spec_readonly_champion_view`
(engine.rs); `install_champion_views_copies_and_checks_sha`, `brief_mentions_champion_path`,
`collect_build_known_sha_is_no_change`, `finish_attributes_derived_rows` (objstep.rs);
`build_config_champion_has_no_secrets`, `build_kernel_resolves_champion_from_own_build_output`,
`build_kernel_extracts_public_champion_by_sha`, `build_cell_find_comp_dir_skips_sources`,
`verify_kernel_comp_dir_skips_attached_outputs`, `local_kit_champion_path` (kernel.rs);
`test_unpack_keeps_one_task_sha_checked` (kit/tests/test_objective_tool.py).

Carrier tests: `serve_start_sync_creates_a_private_carrier_and_versions_on_change` and
`plan_gates_licence_and_local_copies` (carrier.rs, fake kaggle CLI);
`carrier_refs_status_and_privacy`, `dataset_calls_refuse_other_datasets`, `allowlist` and
`check_build_sources_refuses_secret_kernels` (kjobs.rs); `push_build_attaches_the_champion_carrier`
and `reverify_and_local_copy_come_from_the_carrier` (objstep.rs);
`build_kernel_resolves_champion_from_carrier_mount` and `verify_kernel_resolves_carried_artifacts`
(kernel.rs).

Not covered by a test:
- The no-change debug round. Resuming the worker needs a live Claude session; only the commit
  path is tested.
- The carrier's background `kick` loop (a no-op under `cfg(test)`). `sync` itself is tested
  directly.
- The real Kaggle CLI's output wording and the real mount path of a private dataset in a kernel.

