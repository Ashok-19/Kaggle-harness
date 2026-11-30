# App visual redesign: see the harness at a glance

Status: reviewed by Opus (30 Nov 2026). The "Revisions after review" section right below supersedes the rest of the doc wherever they differ. Milestones R1–R5 are being built. It keeps the app's structure (sidebar, title bar, panes, screens) and changes how information is **presented**: graphs first, text on demand. It also adds the missing configuration and a Claude Code style model picker per role.

## Revisions after review

### What the review changed

**Rendering.** iced 0.14 already draws cached meshes under the current transform (`iced_wgpu` lib.rs:882), so panning cached geometry needs no extra check. The real risks, now handled in §5:
- With viewport culling, the static layer must be rebuilt when a pan leaves the culling margin. The margin is one viewport on each side, and a rebuild happens at most once per pan gesture step.
- The tiny-skia fallback renderer redraws every frame. The bench reports which backend it ran on, and a budget miss on tiny-skia is not a release blocker.
- Within one layer, quads draw under meshes. Hover and selection rings go into their own `with_layer` so they sit above the geometry.

**Tree layout.** A Walker/BJL tidy tree re-centres parents and shifts siblings when a child arrives, which breaks "nothing jumps". (a) becomes an **indented dendrogram**: one row per experiment in time order, indented by depth inside its family block. A new experiment only appends a row. Structure mode only: no time mode and no 5,000-node machinery in its first release.

**Service cost.**
- `ledger_series` re-reads every event on each call (`api/views.rs:553`, `events.rs:147`). The overview glance row must not multiply that by the number of competitions. One batched `overview.glance` serves every competition from a cache keyed on each file's length and mtime, so a file is scanned once per change.
- The Compute screen polls `limits.status` every 2 s (`data.rs:1626`). Occupancy (d) therefore takes `since=` and returns only what changed.

**Deferred.**
- **Medal lines:** they need a new download of the full leaderboard. They are left out until that is designed on its own.
- **Visuals:** (h) orchestrator, (g) tokens, the (f) timeline strip, and summaries above every list.

**Data facts.**
- **Pivots** come from the `worker_refuted` and `worker_blocked` events (`objstep.rs:331`, `:334`), never from failure text. The same events decide the refuted and blocked outcomes.
- **Hidden information.** An audit shard's kernel ref points at a salted script, so `ExpStage` never records a kref for shards. A check's salt items carry only the salt's index and pass/fail: no salt id, no per-salt cost.

### Ranking (build order)

| # | Milestone | Size |
|---|---|---|
| R1 | Role resolution and the model/effort picker, with fast mode locked | M |
| R2 | Configuration with guard rails | M |
| R3 | Viz base (glyphs, palette, hatching, layers, tests) | S |
| R4 | (e) Where it stopped | M |
| R5 | (c) score-progress extensions and the Overview glance row (sparkline, glyph strip of the last 30 experiments, champion) | M |

After the coordinator merges R1–R5:
- (a) in structure mode with family collapse;
- the (b) funnel header from `stages.jsonl`;
- (d) live occupancy only.

### UX corrections

- **Glyphs:** at least 10 px; hub nodes 14 px.
- **Status colours,** one meaning each:

  | Status | Colour |
  |---|---|
  | Promoted | success green |
  | Banked | blue |
  | No gain | muted |
  | Refuted | violet `#A98EE0` / `#6E52B8` (X glyph) |
  | Blocked | amber (bar glyph): the only use of amber in a visual |
  | Failed | pink `#D77FA8` / `#B04A7C` (hollow diamond): the only use of pink |
  | Running | accent |
  | LB probe | teal |
  | Queued | faint |

  Pink no longer means two things, and amber is no longer reused.
- **Competitions** never take a status colour. A competition is a two-letter monogram on a neutral fill (`bg.raised`). Where two competitions sit side by side, the second gets a hatched neutral fill, drawn as real line geometry.
- **Bands** use `bg.raised` at full strength, plus hairline edges, so they still show in the light theme.
- **Graph/Table toggles** only on the big visuals ((a), (b), (d)). Elsewhere the text stays where it is, and `viz.default_view` sets the starting view.
- **"Is it running safely?"** shows only facts the service already computes: the overage stop, GPU pace, the Colab cap, Claude pacing and audit verdicts. No fact is guessed by the app.

### CLI facts (model picker)

- The model ids in §4.2 are right.
- `--effort` silently downgrades an effort a model doesn't support. The service's effort refusals are for clarity, not safety.
- An unsupported fast mode is silently ignored by the CLI.
- `fastMode` is a real settings key. `--setting-sources ""` (`engine.rs`) already shuts out the user's own `/fast`.
- **The fast-mode spend guard in §4.4 is unsafe:**
  - the cap would be checked only at start;
  - `cost_usd` is an estimate;
  - fast-mode credits most likely trip G07 (`usage.rs:436`), which halts every competition.

**So fast mode ships locked.**
- Every generated worker settings file carries `"fastMode": false`.
- The picker shows the toggle disabled, labelled "not allowed: zero extra spend".
- There is no allow path, no `models.fast.allow` and no cap in this release.
- `hk models check` is dropped. The catalogue's per-model effort and fast flags are data for the UI only.

### Roles (as on main now)

The roles that call a model:
- experimenter, plus its escalation;
- strategist and strategist_fresh;
- auditor;
- researcher (deep and light);
- digester;
- adapter_author (today it borrows the strategist's settings, `daemon.rs:327`);
- interviewer and the kickoff helpers (classifier, extractor).

**Escalation** (`step.rs:1013`, hard-coded opus/medium) resolves to the configured escalation, but never below the experimenter's own model tier or effort. It never inherits fast mode.

### Configuration guard rails

- **Floors:** Claude slots at least 2; Kaggle CPU sessions at least 2.
- **`min_rel_gain`** must be greater than 0.
- **Loosening acceptance asks for confirmation,** just as raising spend does: lowering `min_rel_gain`, or raising `smoke_gate`.
- **`audit_salts` and `audit_shards`** apply to the next candidate only. A verification already in flight keeps the plan it started with.
- **The settings view is built field by field,** never a dump of comp.json. A snapshot test proves that `score_salt` never reaches the app.
- **Not editable:** `code.internet`. `target_score` is display-only in this release.
- **`model_rank`** matches the catalogue exactly instead of by substring.
- **`max_turns`** outside 1–500 is refused, not silently clamped (`api/config.rs:186`).

### As built (R1–R5)

**R1: roles.**
- The catalogue and the role table live in `hk-proto/src/models.rs`.
- `harnessd/src/roles.rs` resolves each field in order: the competition override (`Comp.roles`, now a map of overrides, so old comp.json files load as full overrides), then `<hk_home>/roles.json`, then the parent role, then the built-in default.
- New `roles.get` and `roles.set`. `comp.settings.set` uses the same checks.
- Escalation: `roles::escalate`.
- Workers' settings carry `"fastMode": false`.
- A test refuses model names written at call sites.
- The app has a picker in a competition's Settings tab and a new Settings › Models page. The fast-mode switch is shown locked.

**R2: configuration.**
- New fields in the competition settings: lanes, smoke rows, `ObjectiveSettings`, `CodeSettings`, and a read-only `target_score`.
- `concurrency.get` and `concurrency.set` (`<hk_home>/concurrency.json`): Claude slots 2–4, Kaggle CPU sessions 2–5, GPU 1–2, read once per process. The `HK_KAGGLE_*` env vars still override for tests and instances.
- `accept_task` judges a candidate by the salt plan it ran with.
- `comp.get` redacts the score salt too.

**R3: viz base.** `hk_ui::viz` uses quads plus the existing feathered meshes, not the `canvas` feature: lyon isn't in the lockfile, and the glyphs, hatching and sparklines don't need it. The status pink was tuned to `#F5B8D2` (dark) and `#7D2456` (light), so failed vs blocked and failed vs running stay ≥ 10 ΔE under tritanopia.

**R4: checks.**
- `harnessd/src/checks.rs` builds the checks; `ExpDetail.checks` carries them.
- The experiment detail draws the bands; its text stays below.
- The transcript's stage card is unchanged for now.

**R5: scores.**
- `api/glance.rs` caches the events digest per workspace, keyed on the events files' length and mtime. `ledger.series` now reads it instead of scanning the log on every call.
- `overview.glance` serves every competition's row from a cache keyed on the ledger, state, comp and events files.
- `Series` gains `frontier`, `public_claims`, `target` and `tasks`.
- The chart draws the frontier dashed and the target dotted, plus per-task small multiples for exact-objective competitions.
- The Overview card shows the glance row: best-so-far with the top 3 and target, the last 30 outcomes as glyphs (hover: the experiment in words; click: open it), and the counts in words.
- No medal lines.

**Screenshots:** 137–150, listed in `crates/hk-app/scripts/shots-visual.list` and `shots-visual-tall.list`. They were taken with `BIN=target/debug/hk-app` against `hk mock-serve`, with `HK_HOME` set to a scratch folder.

### As built (M6–M8)

**M6: the trajectory tree.**
- `exp.tree` (`api/tree.rs`) serves the tree from a cache keyed on the ledger, state, comp, ideas and events files.
- Families are famkey's canonical keys; polish and harness runs get their own families.
- Waypoints are the pivot events from the events digest, then debug rounds.
- Outcomes add `polish`, drawn as a new sky triangle glyph.
- The new **Trajectories** pane (`Pane::Map`) is an append-stable indented dendrogram (`crate::tree`, `ui::tree_view`):
  - one row per experiment in time order;
  - a dotted trunk from the goal to "what we wanted", with the champion's path in green;
  - automatic family collapse above 60 rows;
  - hover in words, click to open, wheel and drag to pan, Ctrl+wheel to zoom;
  - a Graph | Table toggle.
- Layout bench: 0.45 ms for 150 experiments, 12 ms for 5,000 (debug build). Frame-geometry bench: 0.76 ms with all 150 rows in view.

**M7: the funnel.** `stages.funnel` (`api/funnel.rs`), cached on `stages.jsonl`, gives per stage how many experiments reached it, stopped there or are in it now, plus the top stop reasons. The Ledger pane opens with "Where experiments stop".

**M8: live occupancy.**
- `compute.occupancy` (`api/occupancy.rs`) reads, without locking or removing anything:
  - the Claude slot files, which now record the competition and when it took the slot;
  - the Kaggle session records and waiting markers;
  - the Colab jobs.
- It answers `{rev, unchanged: true}` when `since_rev` still matches, so the 2-second poll sends almost nothing.
- The app builds a two-hour history from these deltas (`crate::occupancy`) and draws one lane per slot on the Compute screen. Holds show as competition monograms on neutral fills; the second competition is hatched.

**Screenshots:** 151–158 (`shots-tree.list`, `shots-occupancy.list`, with `TREE_FX=1` adding the 150-experiment fixture `scripts/tree_fixture.py`).

## Why

The user, verbatim: "currently everything is in text which makes it hard skim through a lot of things and hard to interpret. a visualization like in the image would be useful. ... I like the way everything's organized in the app but what i dont like is the way it is presented. also there's some lot of missing customizations on config, also the model thing i told you and lot more."

What the screenshots show today:

| Screen | Today | Problem |
|---|---|---|
| Overview (02, 86) | One card per competition: five numbers and one text line | No trend, no sense of progress or health |
| Ledger (106) | A CV vs LB chart, then a text table | The chart is the only picture in the app, and it shows scores only |
| Experiment detail (109) | Metric strip, then paragraphs: idea, notes, acceptance, audit | Why it stopped is buried in "gain +0.050279 (90% CI …) P(better) 0.979 … need P>=0.8" |
| Jobs (111) | GPU bar, then a text list of kernels | Concurrency and contention between competitions are invisible |
| Compute (117) | Limits form and a week grid | No history of who used which slot |
| Objective bank (118) | Three text tables | No picture of per-task headroom or salts |
| Settings, roles (131) | Three roles, model and effort as free text | Five roles missing, no effort rules, no fast mode |

The reference image is from "Rethinking Claude Code Best Practices" (Lydia Hallie, Anthropic). Its visual language, which this design adopts:

- **Branching trajectories:** one request fans out into distinct outcomes; the wanted one is green, on a dotted straight line from the start.
- **A session timeline:** a horizontal line with step nodes and a labelled checkpoint.
- **"Where does each attempt stop?":** parallel paths of steps across a "before execution" and a "during execution" band, with the stopping point highlighted.
- **Two-question framing:** "Is the code high-quality?" / "Is it running safely?".
- **Orchestrator fan-out:** one session dispatching threads and tracking what comes back.
- **Minimal dark aesthetic:** thin lines, small square nodes, few words.

## 1. Principles

1. **Glanceable first, text on demand.** Every list or table gets a visual summary above it. Details come on hover (tooltip) and on click (the detail pane). The list or table stays where it is, below the visual.
2. **One visual language.** The same nodes, edges, lanes, bands and status glyphs everywhere, in light and dark (§1.1). One widget family draws all of it (§5).
3. **Colour-blind safe.** Status is never colour alone: every status has its own glyph shape (§1.1). Colours come from the existing muted Okabe-Ito chart palette (`chart.rs:570`, docs/app-restyle.md "Chart palette"). A unit test simulates deuteranopia, protanopia and tritanopia and checks every status pair (§5.6).
4. **Nothing hidden behind a picture.** Anything shown visually is also reachable as text:
   - every visual has a one-line text summary above it ("128 experiments · 9 families · 3 promoted · 41 refuted · 2 running");
   - every visual has a **Graph | Table** segmented control; the table holds every value the graph encodes;
   - every node and bar has a tooltip with its exact numbers, and a click opens the existing text detail;
   - "Copy as TSV" on every table view, like the ledger today.
5. **Quiet.** Accent (`#E17051`) stays reserved for live activity (docs/app-restyle.md "Colours"). Running things are the only animated marks, and they are static under reduce-motion or when unfocused.
6. **No new idle cost.** The app's budgets stand: 0 frames when idle, p99 frame < 6.9 ms (144 Hz) while panning or scrolling (docs/app-plan.md "Toolkit spike").

### 1.1 The visual grammar

**Elements.**

| Element | Spec (at 100% zoom; scales with app zoom) |
|---|---|
| Node | Square, 8 px, radius 1.5. Hub nodes (goal, family, run) are 12 px. |
| Start node | A grey rounded rectangle (`bg.raised`, radius 6) holding up to 40 characters, like the talk's start node. |
| Edge | 1.25 px cubic Bézier, x-monotone, horizontal tangents at both ends. Neutral is `text.muted` at 55%; a highlighted path is 2 px in its status colour. |
| Waypoint | 5 px hollow square on an edge: a debug round or a pivot. |
| Goal line | 1 px dotted straight line from the start node to the target node ("what we wanted"). |
| Lane | A horizontal row, 20 px (16 compact, 24 comfortable, following `density`), with hairline separators and a 120 px label column. |
| Band | A full-height background tint (`bg.raised` at 50%) with a 12 px muted label at its top: "Local", "On Kaggle", "Decision". |
| Bar | Rounded 3 px, 45% alpha fill with a 1 px full-colour edge (the week-grid style in 117). |
| Axis | 12 px muted labels and hairline gridlines, the existing chart rules (`ui/chart_view.rs:240`). |

**Status glyphs.** One table, used by the tree, the timelines, the chart scatter, the stage diagram, the overview strips and the ideas board. The words are the ones the ledger already uses.

| Status | Glyph | Dark | Light | Word |
|---|---|---|---|---|
| Promoted (was champion) | Filled square with a 1 px halo | success `#6FBF86` | `#2E7D4F` | Champion / Promoted |
| Banked | Filled square | blue `#6F9EF5` | `#2563C9` | Banked |
| Scored, no gain | Hollow square | `text.muted` | `text.muted` | No gain |
| Refuted (dead end) | Square with an X | pink `#D77FA8` | `#B04A7C` | Refuted |
| Blocked | Square with a horizontal bar | amber `#D6A645` | `#8A5D00` | Blocked |
| Failed (worker, lint, smoke, run, score mismatch) | Hollow diamond | pink `#D77FA8` | `#B04A7C` | Failed: lint |
| Stopped by the user | Hollow circle | `text.muted` | `text.muted` | Stopped |
| Running | Ring, spinning only when allowed | accent | accent | Running: full |
| Queued (ideas, waiting for a slot) | Dashed hollow square | `text.faint` | `text.faint` | Queued |
| LB probe | Plus (the chart's existing LB mark) | teal `#4FB39A` | `#1F7A63` | LB 0.8014 |

Two changes to today's chart follow from this: "new best" moves from an amber square to the promoted glyph, and "failed" moves from a hollow circle to the hollow diamond. The light shades are the existing `chart::palette(false)` values (`chart.rs:596`).

**Competition colour.** Charts that mix competitions (compute lanes, tokens) colour each competition automatically from the six-colour chart palette, in sidebar order. Every bar at least 18 px wide also carries a two-letter monogram, so colour is never the only key. The user cannot pick these colours: docs/app-polish.md rejects "colour per competition" as a setting, and this keeps to that.

## 2. Visualizations

Data sources are cited as `file:line`. "New" marks a field or method this design adds. Every new method is `Read` class unless marked otherwise, so `hk mock-serve` and a held service answer it (`hk-proto/src/methods.rs:7`).

### Where each one lives

| Visual | Where | Replaces or sits above |
|---|---|---|
| (a) Trajectory tree | New **Map** pane (`Pane::Map`, Lucide `git-fork`), tab "Trajectories" | Nothing today; the ledger stays |
| (b) Lifecycle timeline | Ledger pane, a **Chart \| Timeline** control above the table | Above the ledger table |
| (c) Score progress | Ledger pane chart (extended); a mini version in each Overview row | The CV vs LB chart (106) |
| (d) Compute lanes | Compute screen (every competition); Jobs pane (one competition) | Above "Sessions in use" and the jobs list (111, 117) |
| (e) Where it stopped | Experiment detail, top; inline in the transcript's stage card | The "Acceptance" paragraph (109), which moves below |
| (f) Discussion insights | Records pane, new **Discussions** tab; host items in the Overview | Nothing today |
| (g) Tokens and cost | Compute screen, new "Claude usage" section | Above "Claude usage pacing" |
| (h) Orchestrator | Map pane, tab "Orchestrator" | Nothing today |
| Two questions | Overview top | The "1 competitions · 0 running" line (02) |

### (a) Experiment trajectory tree

The reference image applied to a competition: the goal on the left, idea families branching out, experiments chained by parent, pivots and debug rounds as waypoints, outcomes as end nodes, and the target as the green "what we wanted" node on a dotted line.

```
                       ┌─ ■ e0004 ─────── ■ e0006            (green path: the champion line)
 ┌──────────────┐  ◇ rule-based WCG ──□ e0005
 │ titanic:     │──◇ gbdt ──□ e0001 ──▫──▫── ⊠ e0009 "refuted: target encoding"
 │ top-3 private│  ◇ knn ── ⊟ e0011 "blocked"
 └──────────────┘  ◇ [ensembles · 23 runs ▮▮▮▯▯] (collapsed)
        ·····················································  ● 0.8436 → target 0.86 ("what we wanted")
```

**Layout.**
- **Columns by depth:** the goal at x = 0, family hubs at x = 160, then experiments at 120 px per depth step. An experiment is the child of its parent when the parent is in the same family. Otherwise it is a child of its family hub, and a faint dotted secondary edge shows "built on e00xx" across families.
- **Rows:** a tidy tree (Buchheim–Jünger–Leipert's linear-time Walker) laid out per family block. Family blocks stack vertically with a 16 px gap and a faint band behind each. Families are ordered by their first experiment, and children by time, so new data only appends: nothing on screen jumps when an experiment arrives.
- **Edges** are cubic Béziers with control points at half the horizontal distance, like the talk's curves.
- **Waypoints:** a debug round is a neutral waypoint and a pivot is a waypoint in its outcome colour (pink for refuted, amber for blocked). They sit evenly along the edge into the experiment.
- **The goal line:** dotted, from the goal to a target node at the right edge, labelled with the target value. The path from the goal to the current champion is drawn 2 px in success green; promoted ancestors on it are filled green squares. When the champion reaches the target, its edge joins the target node solid.
- **Time mode** (a toggle): x is dispatch time instead of depth, and the family bands stay. It answers "when", where depth mode answers "what built on what".

**Scale (100+ experiments).**
- **Collapse.** A collapsed family is one bundle node: a stacked-square glyph, "gbdt · 23 runs", and a 40 px outcome bar with segments in status colours (exact counts in the tooltip).
- **Auto-collapse.** When more than `viz.tree_auto_collapse` (default 60) nodes would show, families with nothing running and no promotion in 48 h collapse, oldest first. A family the user expanded or collapsed keeps that choice, saved per competition in `layout.json` (`layout.rs`).
- **Zoom and pan.** Ctrl+wheel zooms at the cursor (0.25×–4×). Drag or the wheel pans. F fits the whole tree and 0 resets.
- **Semantic zoom.** Labels show at zoom ≥ 0.75. Below 0.5, nodes merge into family bundles, and the minimum drawn node is 4 px.
- **Filter.** Type to filter by exp id, idea text or family, or pick outcomes; anything that doesn't match fades to 25%.
- **Upper bound.** 5,000 experiments laid out in < 10 ms on the target laptop (§5.5). Beyond that, the API returns older families pre-aggregated.

**Data.** New `exp.tree {slug}` → `ExpTree`:

```rust
pub struct ExpTree {
    pub goal: GoalView,            // target text, target value and its source, metric, direction
    pub families: Vec<FamilyView>, // id, label, first_ts, last_ts, counts per outcome
    pub nodes: Vec<TreeNode>,
    pub champion_path: Vec<String>, // exp ids from the first promotion to the current champion
    pub rev: String,
}
pub struct TreeNode {
    pub exp: String, pub parent: Option<String>, pub family: Option<String>,
    pub idea: Option<String>, pub ts: String, pub task: Option<String>,
    pub outcome: String,           // promoted | banked | no_gain | refuted | blocked | failed | stopped | running
    pub failure_kind: Option<String>, // lint | smoke | run | score_mismatch | worker
    pub holdout: Option<f64>, pub lb: Option<f64>,
    pub debug_rounds: u32, pub pivots: Vec<Pivot>, // {ts, kind: refuted|blocked, claim}
    pub running_stage: Option<String>,
}
```

Sources:
- ledger rows: parent, family, status, champion, banked, debug_rounds (`harnessd/src/model.rs:563`; proto `LedgerRow` at `hk-proto/src/lib.rs:1504`);
- "promoted" means the exp is in the best-so-far step line that `ledger.series` already computes (`harnessd/src/api/views.rs:537`); "banked" is `LedgerRow.banked`;
- refuted and blocked come from the failure text "refuted: …" / "blocked: …" that objective workers end with (docs/persistence.md §3), and stopped from `stages::STOPPED` (`harnessd/src/stages.rs:26`);
- pivots come from the `worker_refuted` and `worker_blocked` events (`harnessd/src/objstep.rs:331`, `:334`);
- family labels come from `Idea.draft.family` (`hk-proto/src/lib.rs:1309`), else the harness family `bucket/rephash`;
- running nodes come from running ideas plus the stage timeline's `current` (`hk-proto/src/lib.rs:1844`);
- objective tasks come from `ledger_tasks.jsonl` (`harnessd/src/model.rs:591`).

**The target value.** Today `Comp.target` (`model.rs:117`) is free text ("top-3 on the private leaderboard", "a gold medal"). New `Comp.target_score: Option<f64>`, settable in the competition settings. When it is unset, the service derives one and says how in `GoalView.source`:
- "gold", "silver" or "bronze" in the text: that medal line (§c);
- "top-N": the frontier's N-th score;
- otherwise no target node is drawn, and the goal line ends at the frontier.

**Interaction.** Hover shows the exp id, idea (one line), outcome word, holdout, Δ champion, LB, debug rounds and pivots, each pivot's claim, and runtime. A click opens the existing experiment detail (`RMsg::OpenExp`, as the chart does at `ui/chart_view.rs:205`). Arrow keys move parent, child and sibling; Enter opens. Table view is the ledger with a Family column, grouped.

### (b) Experiment lifecycle timeline

The talk's session timeline across concurrent experiments: one row per experiment, stage segments over time, and the stage where each stopped marked, with why.

```
          Local          │ On Kaggle                                  │ Decision
e0012  ▓▓worker▓▓|lint|  ░build░░░░░ ░verify░░░ ═shard 1═ ═shard 2═    ◆accept ■
e0013      ▓▓▓worker▓▓▓▓▓|lint ✕  "lint: hard-coded .cuda()"
e0014        ▓▓worker▓▓ ⊠ refuted (pivot 1 of 3) ▓▓worker▓▓ |lint| ░build░ …   (running)
       ├────────┼────────┼────────┼────────┼────────┼─────── 14:00 … 20:00
```

- **Rows:** experiments overlapping the time window, ordered by start and virtualised (the ledger table's approach, `ui/table.rs`).
- **Segments:**
  - Claude work (worker and debug rounds) is a solid bar in blue;
  - Kaggle kernels (smoke, full, build, verify) are teal bars;
  - a wait for a Kaggle session or a Claude slot is a dotted line;
  - audit shards are thin parallel sub-bars inside the row, one per shard;
  - acceptance is a diamond tick;
  - an LB probe is the plus mark.
- **Stop marker:** the outcome glyph at the end of the row, plus the stage's `detail` truncated after it ("lint: hard-coded .cuda()"). The tooltip has the full detail.
- **The funnel header** answers the talk's "where does each attempt stop?" for the whole window. Above the rows, one bar per stage shows how many experiments reached it and how many stopped there (e.g. lint 41 → 3 stopped). Clicking a bar filters the rows.
- **Bands** across the header: Local (worker, lint), On Kaggle (smoke, full or build, verify, shards), Decision (audit, acceptance, apply, probe).
- **Window:** 24 h, 7 d or all, the chart's existing range control (`chart.rs:12`). Beyond 7 days, the stage segments of finished experiments merge into one bar per stage.

**Data.**
- `stages.jsonl` and `ExpStage` already exist (`harnessd/src/stages.rs:1`, `hk-proto/src/lib.rs:1823`), as do live `exp.stage` events. New `stages.range {slug?, since, until}` returns every transition in the window, across competitions when `slug` is unset. Today the app can fetch one experiment at a time with `exp.stages`.
- New stage names, added to `hk_proto::stages` (`hk-proto/src/lib.rs:1807`); old rows keep their names and the app maps them:
  - `build` and `verify` for the objective lane, which today records `full` and `score` (`stages.rs:3`);
  - `audit_shard`, with new `ExpStage.shard: Option<u32>` and `kref: Option<String>`, recorded where shards are pushed and collected (docs/speed-2.md §A);
  - `accept`, done or failed, with `detail` from `TaskAccept.detail` (`objective.rs:457`) or `Acceptance.detail` (`accept.rs:10`);
  - `probe`, started at submit and done at score, recorded next to `ops::record_lb` (`ops.rs:797`);
  - `wait`, started and done, around a refused or waiting session or slot take (`sessions.rs:248`, `daemon.rs:194`).

### (c) Score progress

The existing CV vs LB chart, extended. The step line, scatter, LB pluses, gap band and paused spans stay as they are.

- **Our champion:** the best-so-far step line (unchanged), with the scatter in the new glyphs.
- **Per-task champions** (exact-objective competitions): small multiples, one 120 × 40 px sparkline per task under the main chart, each with the task's champion over time and its public best. They replace the top of the objective bank tables (118).
- **The public frontier over time:** a dashed step line. Today `Series.top3_lb` is one number (`hk-proto/src/lib.rs:1694`).
- **Medal lines:** gold, silver and bronze as horizontal step lines labelled at the right edge, drawn in the medal's word plus a 1-letter tag (G, S, B). They are hidden when the competition gives no medals.
- **LB probes:** the plus marks, with pending probes as hollow pluses.
- **The target:** a dotted horizontal line, the same "what we wanted" mark as the tree.

**Data.** New fields on `Series`:

```rust
pub frontier: Vec<StepPoint>,               // top-3 public LB over time
pub public_claims: Vec<StepPoint>,          // objective: the best public title claim over time
pub medals: Vec<MedalLine>,                 // {medal: gold|silver|bronze, ts, score, rank, teams}
pub target: Option<f64>,
pub tasks: BTreeMap<String, Vec<StepPoint>>, // objective: per-task champion over time
pub probes_pending: Vec<LbPoint>,
```

Sources:
- `frontier`: the `frontier` events that `ops::frontier` already writes with the top scores (`ops.rs:839`), read in `ledger_series` the way it reads markers (`api/views.rs:553`);
- `public_claims`: the `public_frontier` events (docs/public-frontier.md "Telemetry");
- `tasks`: `ledger_tasks.jsonl` rows with `promoted: true` (`model.rs:591`);
- `probes_pending`: open `lb_probe` gates and the package governor's pending submission (`hk-proto/src/lib.rs:2269`).

**Medal lines: a correction.** The brief says medal lines come "from the discussion watcher". They can't: the watcher records forum claims (`discussions.rs:76`) and never reads standings. They come from the public leaderboard:
- `ops::frontier` (`ops.rs:839`) today reads the top 3 through `Kaggle::leaderboard_top` (`kjobs.rs:1503`).
- New: once per frontier refresh, at most every 6 h, it downloads the full public leaderboard (`competitions leaderboard <c> --download`) through the existing download gate, counts teams, and applies Kaggle's medal table:

  | Teams | Bronze | Silver | Gold |
  |---|---|---|---|
  | 0–99 | top 40% | top 20% | top 10% |
  | 100–249 | top 40% | top 20% | top 10 |
  | 250–999 | top 100 | top 50 | top 10 + 0.2% |
  | 1000+ | top 10% | top 5% | top 10 + 0.2% |

  It stores `State.frontier.medals` and adds them to the `frontier` event.
- The table must be re-checked against Kaggle's progression page when this is built.
- Lines from the public leaderboard are indicative, because the private leaderboard decides medals. The legend says "public-LB medal lines".
- New `Comp.awards_medals: Option<bool>`, filled at onboarding from the competition's category. Playground and Getting Started competitions give no medals, so their lines are not drawn.
- Discussion `lb_cv_insight` entries with a number may appear as small annotations on the chart, labelled "unverified (discussion)".

### (d) Shared compute lanes over time

Who held which slot, by competition, against the fair share.

```
Claude    slot 1  ▓▓tt▓▓▓▓      ▓▓gq▓▓▓▓▓▓▓▓       ▓tt▓
          slot 2      ▓▓gq▓▓▓▓▓▓▓      ▓▓tt▓▓
          slot 3  ┄┄┄┄ share line: 2 each while both wait ┄┄┄┄
Kaggle    CPU 1-5 ░tt░░ ░gq░░░░ … (5 rows)             ╳╳ waiting: tt (hatched)
          GPU 1-2 ░░gq T4×2░░░░░░░
Colab     VM 1-3  ░tt cpu-hm░
Local     ▔▔C1 busy▔▔▔▔  ▔M1 tight▔        (adaptive levels as a background band)
```

- **Rows:** one per slot, grouped by resource: Claude slots (3, `daemon.rs:48`), Kaggle CPU (5) and GPU (2) sessions (`sessions.rs:377`), Colab VMs (`max_vms`, `colab.rs:27`), and one local row.
- **Bars:** a hold, coloured by competition with its monogram. The tooltip has the competition, exp, purpose (worker, smoke, full, build, verify, audit shard, ingest, analysis, split, probe, digest) and duration. A click opens the experiment.
- **Fair share:** while two or more competitions want a resource, a dashed line inside its group marks each competition's share, ceil(cap / competitions wanting) (docs/mechanics.md §4, "Fair share (0.1.15)"). Waiting spans are hatched bars below the group, so "titanic waited 40 min for a CPU session while gq held its 3 of 5" is visible.
- **The local row** shows the adaptive controller's CPU and memory levels as a background band (C1–C3, M1–M3; `hk-proto/src/lib.rs:2845`), with evictions as ticks.
- **Above it** sit the existing meters (sessions in use, GPU quota with its pace line, Colab CU against its cap), turned from text into labelled bars.
- **Window:** 24 h by default; 7 d with bars under 1 px merged.

**Data.** New `compute.timeline {since, until}` → `ComputeTimeline { resources: Vec<Resource {kind, slots, cap}>, holds: Vec<Hold {resource, slot, comp, exp, purpose, start, end}>, waits: Vec<WaitSpan {resource, comp, start, end}>, shares: Vec<ShareStep {resource, ts, wanting, share}>, local: Vec<LevelSpan> }`.

Today slot and session state is live-only (lock files), so history needs one new writer. `<hk_home>/compute_log.jsonl` is append-only, kept 30 days by `retention.rs`, and written at:
- `Governor::hold` / `release` and the reaper (`sessions.rs:297`, `:314`);
- `acquire_slot` and the slot's drop (`daemon.rs:194`);
- the fair-share refusals that leave a waiting marker (`sessions.rs:232`, `daemon.rs:97`);
- Colab reserve and settle rows, which already exist in `colab_ledger.jsonl` (docs/colab.md "Ledger");
- adaptive level changes, already sent as `limits.adaptive` events.

For time before the log existed, the service backfills from `jobs.jsonl` (`JobRecord` ts, elapsed_s, accel at `model.rs:633`) and from run start and end times (`RunInfo`, `hk-proto/src/lib.rs:2348`). Backfilled holds carry `derived: true` and show without slot numbers.

### (e) "Where did this candidate stop?"

The talk's stopping-point diagram for one candidate: two parallel paths (the candidate and, under it, the champion it was measured against) across three bands. The failing check is highlighted with its numbers.

```
            Local              │ On Kaggle                          │ Decision
candidate   ■ worker ── ■ lint ─┼─ ■ build ── ■ smoke ── ■ full ── ■■■■■■□■ salts ─┼─ ⊠ acceptance
                                │   0:42      41.9      41.6      7/8 passed        │  salt 6 failed: error
champion    ■ ────────── ■ ─────┼─ ■ ──────── ■ 41.5 ── ■ 41.5 ── ■■■■■■■■ 8/8 ──┼─ ■ champion since Sat
```

- **Nodes are checks.** Each has a state (pass, fail, skip, pending, running) and, where there is one, a number and a threshold: "smoke 41.9 ≤ 1.02 × 41.5 = 42.3 ✓", "P(better) 0.50 < 0.80 required".
- **The failing check** is drawn in its status colour with a 2 px outline, and its sentence sits under it in primary text. Checks after it are dashed and faint ("not reached").
- **Salts** are 8 small squares (passed filled, failed with an X), the worst-salt cost and the spread.
- **The holdout lane** chain: worker → lint → smoke → full → score (holdout, spot check) → audit (verdict, leakage, claims) → acceptance (gain, 90% CI, P(better) against `required_p_better(k)` from `accept.rs:37`) → champion → LB probe.
- **The objective lane** chain: worker (outcome; pivots k of 3) → lint → build → smoke against the gate (`smoke_gate`, `model.rs:222`) → full → salts (`audit_salts`, `model.rs:210`) → acceptance (relative gain > `min_rel_gain` and > the salt spread, `objective.rs:457`) → promoted.
- **Every check** is also a line in the Table view and stays in the detail's text below, so nothing is lost.
- **Inline in the transcript:** the stage card (`screens/comp.rs:528`) becomes a compact one-row version of the same chain (nodes and edges instead of icon-and-word pairs). It keeps "Detail ›".

**Data.** New `ExpDetail.checks: Vec<Check>`:

```rust
pub struct Check {
    pub stage: String, pub label: String,
    pub band: String,              // local | kaggle | decision
    pub state: String,             // pass | fail | skip | pending | running
    pub value: Option<f64>, pub threshold: Option<f64>, pub cmp: Option<String>, // "<=", ">", ...
    pub unit: Option<String>, pub detail: String,
    pub champion_value: Option<f64>, // the parallel path
    pub items: Vec<CheckItem>,       // salts: {id, ok, value}
}
```

A new pure module, `harnessd/src/checks.rs`, builds it from what the service already computes: `CandResult` (`objective.rs:387`), `accept_task` (`objective.rs:457`), the holdout `Acceptance` (`accept.rs:10`), the audit verdicts and the stage timeline. The app never parses detail strings.

### (f) Discussion insights

Cards and a timeline, with pinned (host) items marked.

- **Timeline strip** (30 days): one mark per entry. The shape shows the kind and the size shows importance (1–3). Pinned topics get a filled square with a "Host" tag.
- **Cards**, grouped by kind: rule clarifications and data issues first (they stay until replaced), then insights, techniques, dead ends, tools.
- **Each card:** the claim (at most 300 characters), number chips ("CV 0.912", "LB 0.905"), the topic title, the age, "Unverified (discussion)", and "Open on Kaggle". The link is built in the app from the competition and topic id; no URL from the data is followed.
- **Overview:** a pinned or importance-3 rule or data item shows as a muted badge on the competition row.
- **Header line:** the next poll time, topics due, and digests today against the cap of 12.

**Data.**
- New `discussions.list {slug, all}` → entries from `intel/discussions/entries.jsonl` (`discussions.rs:98`; `Entry` at `discussions.rs:76`) with each topic's title and pinned flag (`TopicState`, `discussions.rs:43`). Superseded entries appear only with `all`.
- New `discussions.status {slug}` → `next_poll`, `backfilled`, topics due, digests today.
- Proto gets `DiscussionEntry` and `DiscussionStatus`.

### (g) Tokens and cost

- **Per competition:** a horizontal bar stacked by role, with a By role | By model toggle. Labels give tokens (input, output, cache read, cache write) and the estimated metered cost.
- **Per day:** 14 columns stacked by competition.
- **Per run:** a dot plot of cost per run by role, to spot outliers. A click opens the run's transcript (the run picker).
- **Table view:** competition × role × model × day.
- **Wording:** on a subscription, `cost_usd` is the CLI's metered estimate, not a bill, and the header says so. Fast-mode runs, if ever approved (§4), are the only real extra spend. They get a separate red-outlined segment and a meter against the approved monthly cap.

**Data.**
- New `usage.breakdown {since, until, slug?}` → rows `{comp, role, model, day, runs, input, output, cache_read, cache_write, cost_usd, fast}`.
- Source: `tokens.rs` already parses every run's transcript into `RunMetrics` with role, model and tokens (`tokens.rs:44`). Parsing every transcript on each call is too slow, so each run's metrics are cached once it ends at `runs/<run>/metrics.json`.
- Runs that are not experiment workers are included: kickoff interviewer and helpers (`kickoff.rs:371`), the digester (`discussions.rs:431`) and the researcher (`research/lane.rs:255`).
- `tokens.report` (`hk-proto/src/lib.rs:2945`) stays for the per-run waste view.

### (h) The orchestrator view

One planning session fanning out to the work it dispatched, and what came back.

```
 strategist 06:08 (stall)  ●──┬── i0010 queued  ┄
  "6 proposed · 4 ran ·      ├── i0011 ──── ■ e0012 promoted
   1 promoted · 2 refuted"   ├── i0012 ──── ⊠ e0013 refuted
                              ├── i0013 ──── ◇ e0014 failed: lint
                              └── ⚑ plan change (applied 07:08)
 fresh-eyes 02:00            ●──── i0009 ──── □ e0010 no gain
 researcher 01:12 (ask)      ●──── i0008 rejected: duplicate of t0002
```

- **Left column:** the planning runs (strategist, fresh-eyes strategist, researcher), newest at the top, each with its reason and mode.
- **Middle column:** the ideas each run proposed. **Right column:** the experiments those ideas became, with their outcome glyphs. A plan change the run proposed is a flag node.
- **Return summary:** a chip on each run node, the talk's "tracking what comes back".
- **Edge order:** barycentre ordering limits crossings. Selecting a run highlights its subtree and dims the rest.

**Data.** New `orchestrator.view {slug, since}` → `Vec<OrchRun {run, role, started, ended, reason, mode, proposed: Vec<String>, plan_gate: Option<String>, usage}>`, joined in the app with ideas (`Idea.exp`, `hk-proto/src/lib.rs:1309`) and `exp.tree` outcomes.
- `strategist_done` already lists the proposed idea ids (`daemon.rs:396`), and `fresh_eyes_done` does too (`daemon.rs:442`). Both gain the run tag (`run`, `daemon.rs:310`), so a run links to its transcript.
- The researcher's run record (`research/lane.rs`) gains `proposed`.
- Ideas proposed before this change match by time: idea `ts` inside the run's start and end, with the same source role. These links are drawn dotted.

### Two questions, and a glance row per competition

**The Overview top** gets the talk's two big framing questions, one answer each, with three supporting facts:

| Question | Answer from | Facts shown |
|---|---|---|
| **Are we improving?** | Champion vs the target or the next medal line, and the time since the last promotion | Gap to the next medal; promotions in 24 h; stall count |
| **Is it running safely?** | Every zero-spend and safety rule at once | No overage stop (`usage.rs:432`); GPU within pace; Colab within cap; Claude usage under the curve; label isolation in force; audits passing; no open data-issue discussion |

The answers are "Yes", "Not yet" or "No: <the first failing fact>". Each fact links to its screen.

**Each competition row** becomes one glance line:
- the name and status glyph;
- the (c) sparkline with medal ticks;
- a glyph strip of the last 30 experiments;
- a 24 h lane strip (a mini (d): how many slots it held);
- the champion with Δ to the next medal;
- the gate count.

### Every list and table gets a summary

| List | Visual summary above it |
|---|---|
| Inbox | A gate-age strip: one mark per gate by age, auto-apply countdowns as rings |
| Ideas board | A funnel: queued → running → done or rejected, split by source (user, strategist, research, auditor, worker) |
| Directions | Enforcement counts per direction (refusals it caused) as small bars |
| Research questions | Status strip: open, answered, closed |
| Tombstones | Bars by family, refutations over time |
| Plan history | A version timeline with applied, vetoed and restored marks |
| Ledger | (c) and (b) |
| Jobs | (d) for one competition, plus the GPU week as a stacked bar (used, open, remaining) with the pace line (`GpuCompUse`, `hk-proto/src/lib.rs:2098`) |
| Objective bank | Per-task small multiples: our champion, banked candidates and the public best on one cost axis; salts as squares |
| Event log | An event-density strip by kind (errors, gates, champions) |
| Audits | A verdict strip (pass, suspect, invalid) over time |
| CV and package | Split epochs on a timeline; package rehearsal as projected runtime against the limit (`PackageJob.projected_s` / `limit_s`, `hk-proto/src/lib.rs:2198`) |

## 3. Configuration the app is missing

An audit of the service's configuration against what the app exposes. The rule from the user's feedback: limits are enforced in code by the service, never by the UI. The app pre-checks only to give an early message, using the same ranges, and the service validates again. Raising spend, compute or autonomy asks for confirmation (`NEEDS_CONFIRMATION`); lowering never does (`api/config.rs:71`).

### 3.1 Competition contract (`Comp`, `harnessd/src/model.rs:93`)

Exposed today through `comp.settings.*` (`CompSettings`, `hk-proto/src/lib.rs:696`; editor `compset.rs`): target, daily submission cap, submission reserve, automatic probes, probe limit, reserve opening hour, GPU hours a week, public code policy, workspace cap, four deadlines, out of scope, three roles, and the allowlist.

| Field | Source | Exposed | Add | Service validation |
|---|---|---|---|---|
| `lanes` | `model.rs:162` | No | Number, 1–4 | ≤ the Kaggle CPU session cap − 1 (one harness lane); raising confirms |
| `smoke_rows` | `model.rs:115` | No | Number | 100–200,000 and ≤ train rows; raising confirms (Kaggle time) |
| `holdout_frac`, `n_folds`, `seed` | `model.rs:111–113` | No | Read-only, plus "Propose a CV change" | Changing them changes the split: only through a `cv_change` gate and a new split epoch (docs/mechanics.md §3) |
| `cv` (`CvSpec`) | `cv.rs:73` | Read-only in Records › CV | "Propose a CV change" form (scheme, columns, gap, horizon, purge, embargo, holdout share) | Opens `cv_change`, never auto-applies; the columns must exist in the data profile; purge and embargo ≥ 0 |
| `code` (`CodeCfg`) | `package.rs:59` | Read-only | Edit `hidden_rows`, `runtime_noise_s`, `package_reserve_h`; the rest read-only with their quotes | `internet` must stay false; `hidden_rows` > 0; reserve 0–9 h; raising the reserve confirms |
| `objective` (`ObjectiveCfg`) | `model.rs:171` | No | An "Exact objective" section, below | Below |
| `target_score` | new | — | Number | Finite |
| `awards_medals` | new | — | Read-only (set at onboarding) | — |
| `discussions` | new: `{enabled, poll_min}` | No (constants at `discussions.rs:28–39`) | Toggle and poll interval | `poll_min` 30–360; digests per day stay at most 12 (a code cap, not a setting) |
| `roles` | `model.rs:121` | 3 roles as free text | §4 | §4 |

**Bug found in the audit.** `settings_set` copies any model string into the role (`api/config.rs:177`), with no check against the CLI's models. A typo is only discovered when a worker fails to start. §4 adds the check.

**Exact objective** (`ObjectiveCfg`). Raising any of these spends Kaggle time and asks for confirmation:

| Field | Line | Range |
|---|---|---|
| `verify_lanes` | `model.rs:202` | 1–4 |
| `build_lanes` | `model.rs:205` | 1–4 |
| `max_candidates` | `model.rs:207` | 1–8 |
| `audit_salts` | `model.rs:210` | 8–32 (at least 8 is already the rule in `accept_task`) |
| `min_rel_gain` | `model.rs:215` | 0 to 0.01 |
| `audit_shards` | `model.rs:219` | 0 to `audit_salts`, and `audit_salts` must divide evenly |
| `smoke_gate` | `model.rs:222` | 1.0–1.5 |
| `build_budget_s` | `model.rs:225` | 600–43,200 (Kaggle's 12 h cap) |
| `desktop_artifact_cap_mb` | `model.rs:232` | 1 to `limits.json` `local.artifact_mb` |
| `targets` (per task) | `model.rs:236` | Positive and finite, per known task |

- `verify_lanes + build_lanes` must stay at or under the Kaggle CPU session cap.
- The pinned fields (evaluator, its sha, `data_sha`, tasks, reference costs, score salt, layout, Docker image) are shown read-only with "pinned at onboarding". The score salt is never shown.

### 3.2 `limits.json` (`limits.rs:57`)

Exposed on the Compute screen (117): the default profile, windows, override and battery. Missing:

| Section | Source | Add | Validation (already in the service) |
|---|---|---|---|
| `local` (`LocalBudget`) | `limits.rs:639` | An "Advanced: local work" section: per-class budgets (ast, hash, assemble, analysis), Bash timeouts, worker CPU-seconds, download caps, free-disk floor, home cap | `validate_local` (`limits.rs:697`): wall and CPU > 0, RAM ≥ 64 MB, cores 0.1–4. Add: `bash_default_ms` ≤ `bash_max_ms` ≤ 600,000; free floor ≥ 5 GB; home cap 1–50 GB |
| `adaptive` | `limits.rs:855` | An "Advanced: yielding to you" section, plus an on/off switch | `validate_adaptive` (`limits.rs:879`): emergency < reserve < tight; busy < heavy < saturated; `cpu_floor` ≥ 0.5. Turning it off confirms (it removes a protection) |

`LimitsPatch` (`hk-proto/src/lib.rs:2698`) gains `local` and `adaptive` sub-patches on `limits.set`.

### 3.3 `colab.json` (`colab.rs:14`)

Exposed: on and off (`colab.set_enabled`). Missing, through a new `colab.set` (Write):

| Field | Validation |
|---|---|
| `monthly_cap_cu` | 0–1000; raising confirms |
| `user_reserve_cu` | ≥ 0; lowering it raises spend, so lowering confirms |
| `auto` | A subset of known machine keys. A100, H100, G4 and the TPUs are refused: they always open a `colab_run` gate (docs/colab.md) |
| `max_vms` | 1–3: the account holds 4 sessions, and one stays the user's |
| `max_accel_vms` | 0–1, as measured (docs/colab.md "Budget") |
| `rates` | Per key, > 0. Never below a learned reading (`colab.rs:31`) |

### 3.4 Other global settings

| Setting | Source | Exposed | Add | Validation |
|---|---|---|---|---|
| GPU user reserve | `gpu.json`, `gpu.rs:46` | No | Jobs pane, under the GPU week | 0 to the weekly total; lowering confirms |
| Kaggle session caps | env `HK_KAGGLE_GPU_SESSIONS`/`_CPU_SESSIONS` (`sessions.rs:379`) | No | `<hk_home>/sessions.json`, on the Compute screen | GPU 1–2, CPU 1–5 (Kaggle's caps); the "too many sessions" penalty still lowers them for an hour |
| Claude slots | const `CLAUDE_SLOTS = 3` (`daemon.rs:48`) | No | `usage.json` `claude_slots`, on the Compute screen | 1–4; raising confirms |
| Usage floor and windows | `UsageCfg`, `usage.rs:101` | Share and 5 h cap only | Floor, and pacing windows as a small table | Floor 0–1 |
| Experimenter escalation | hard-coded `opus`/`medium` (`step.rs:1013`) | No | §4 | §4 |
| Researcher models | hard-coded by trigger (`research/lane.rs:229`) | No | §4 | §4 |
| Kickoff models | hard-coded (`kickoff.rs:684`, `:1156`, `:2177`; `onboard.rs:812`) | No | §4, global only | §4 |

### 3.5 App-side settings (`app.toml`, `settings.rs`)

A small "Visuals" page, with nothing else added:
- `viz.default_view` = graph | table (graph);
- `viz.tree_auto_collapse` (60);
- `viz.labels` = auto | always | never (auto);
- `viz.tree_x` = structure | time (structure).

Motion follows the existing `reduce_motion`.

## 4. Model, effort and fast mode per role

A picker per role that matches Claude Code's, with global defaults and per-competition overrides. The service owns every rule.

### 4.1 Roles

| Role | Today | Scope |
|---|---|---|
| Experimenter | `Comp.roles.experimenter`, sonnet/medium/40 (`model.rs:84`) | Global and per competition |
| Experimenter, escalation | hard-coded opus/medium after a loop (`step.rs:1013`) | Global and per competition |
| Strategist | `Comp.roles.strategist`, opus/high/40 (`model.rs:74`) | Global and per competition |
| Fresh-eyes strategist | reuses the strategist's settings (`daemon.rs:296`) | Global and per competition (inherits the strategist when unset) |
| Auditor | `Comp.roles.auditor`, sonnet/medium/25 (`model.rs:78`) | Global and per competition |
| Researcher (deep) | opus/medium for `ask` and the rest (`research/lane.rs:232`) | Global and per competition |
| Researcher (light) | sonnet/medium for `onboarding` and `sweep` (`research/lane.rs:231`) | Global and per competition |
| Discussion digester | haiku/low, 3 turns (`discussions.rs:432`) | Global and per competition; turns fixed at 3 |
| Kickoff interviewer | opus/medium (`kickoff.rs:684`, `:1156`) | Global only: it runs before a competition exists |
| Kickoff helpers (classifier, extractor) | sonnet/low (`kickoff.rs:2177`, `onboard.rs:812`) | Global only |

**The "planner" in the brief.** In the code, the background planner (`daemon.rs:889–999`) is scheduling, not a model call: it runs the researcher and the strategist with their own settings. It gets no picker of its own; its row in the role list says "uses Strategist and Researcher".

### 4.2 The catalogue

A const table in `hk-proto/src/models.rs`, shared by the service and the app. Both are built from the same commit, and `models.list` serves it so the app never hard-codes the list.

| Label | Id | Alias | Effort | Fast mode |
|---|---|---|---|---|
| Opus 5.5 | `claude-opus-5-5` | `opus` | low–max | Yes |
| Fable 5.2 | `claude-fable-5-2` | `fable` | low–max | Yes |
| Sonnet 5.5 | `claude-sonnet-5-5` | `sonnet` | low–max | No |
| Haiku 5.5 | `claude-haiku-5-5` | `haiku` | low–max | No |
| **More models** | | | | |
| Fable 5.1 | `claude-fable-5-1` | | low–max | No |
| Haiku 4.5 | `claude-haiku-4-5` | | low–max | No |
| Sonnet 5 | `claude-sonnet-5` | | low–max | No |
| Opus 5 | `claude-opus-5` | | low–max | Yes |
| Fable 5 | `claude-fable-5` | | low–max | No |
| Opus 4.8 | `claude-opus-4-8` | | low–max | No |
| Opus 4.7 | `claude-opus-4-7` | | low–max | No |
| Opus 4.6 | `claude-opus-4-6` | | low, medium, high, max (no xhigh) | No |
| Sonnet 4.6 | `claude-sonnet-4-6` | | low, medium, high, max (no xhigh) | No |

- **What is known and what is not.** The full ids follow the brief's two examples (`claude-fable-5-2`, `claude-opus-4-6`). The only known effort exceptions are Opus 4.6 and Sonnet 4.6. A new `hk models check` (Dispatch, run only by the user, never automatically) starts each id once with `--max-turns 1` and records what the CLI accepts. That costs a little subscription usage, no extra spend. Until it has run, the catalogue marks rows "unchecked".
- **Aliases** stay valid input (old comp.json files, the CLI) and display as "opus → Opus 5.5". The picker writes full ids, so an experiment's model is pinned and reproducible. The tooltip says "aliases follow the CLI's latest".
- **Thinking** is effort on current models; there is no separate thinking switch.
- **"(default)"** marks the role's built-in default in its picker. Claude Code's own default doesn't apply to harness roles.

### 4.3 Storage and resolution

- **Global defaults:** `<hk_home>/roles.json` → `{roles: {<role>: {model?, effort?, max_turns?, fast?}}, fast: {allowed, cap_usd_month, approved_at}}`.
- **Per competition:** `Comp.roles` becomes overrides only: `RoleOverride { model, effort, max_turns, fast }`, every field optional, plus new keys for the added roles. Existing comp.json files load unchanged: their three explicit roles become explicit overrides, so nothing they run changes.
- **Resolution:** a new `roles::resolve(comp, role) -> ResolvedRole` takes, field by field, the competition override, then the global default, then the built-in default. It records where each value came from, for the UI.
- **Every model call site** uses it: `run_role` (`daemon.rs:286`), `worker_spec` (`step.rs:168`) and the escalation (`step.rs:1013`), the digester (`discussions.rs:432`), the researcher (`research/lane.rs:229`), and kickoff (`kickoff.rs:684`, `:1156`, `:2177`; `onboard.rs:812`). The mission summary (`ops.rs:142`) prints the resolved values.

### 4.4 Fast mode: off, refused unless supported, approved one role at a time

Fast mode is `--settings '{"fastMode": true}'`. On a subscription it bills usage credits: extra spend, against the user's zero-extra-spend rule. So:

1. **A global switch, off by default.** `models.fast.allow` (Write) turns on `fast.allowed`. It needs a monthly cap in USD greater than 0. It always answers `NEEDS_CONFIRMATION`, with this text: "Fast mode bills usage credits on your subscription. That is extra spend, which the harness otherwise never makes. Allow it for roles you approve, up to $X a month?" Turning it off is one click and needs no confirmation.
2. **Per role:** setting `fast: true` on a role also confirms, every time, naming the role, the model and the cap.
3. **Refusals.** The service refuses fast mode when:
   - the model is not one that supports it (Fable 5.2, Opus 5.5, Opus 5, or an alias that resolves to one);
   - the global switch is off;
   - the month's fast spend has reached the cap.
4. **At worker start (fail closed).** If a role's fast mode no longer applies (the switch was turned off, the cap was reached, or an alias now resolves to an unsupported model), the run starts **without** fast mode and records a `fast_mode_skipped` event. It never spends silently.
5. **How it is passed.** The engine already passes one generated settings file (`--settings <run>/settings.json`, `engine.rs:487`; built in `settings_json`, `engine.rs:263`). Fast mode is a `"fastMode": true` key in that file, not a second `--settings` flag. `init_check` (`engine.rs:516`) also checks that the init event's model is the one requested.
6. **Accounting.** Fast runs are tagged in `RunMetrics` (`tokens.rs:44`), and their `cost_usd` counts against the monthly cap and shows in (g).
7. **Open question before building step 4.** The overage stop (G07) halts all dispatch when a `rate_limit_event` says overage is billed (`usage.rs:436`). It is not known whether fast-mode credits show up as overage. Until the user measures it with one approved run, G07 stays exactly as it is: if fast mode trips it, all dispatch stops, the safe default. The harness never runs that measurement by itself.

### 4.5 The picker

It opens from a role row (Settings › Models for global defaults; a competition's Settings tab for overrides; the composer's pickers for the current competition's experimenter):

```
┌──────────────────────────────────────┐
│ Opus 5.5                          ✓  │
│ Fable 5.2                            │
│ Sonnet 5.5 (default)                 │
│ Haiku 5.5                            │
│ More models                        ▸ │──┐ Fable 5.1, Haiku 4.5, Sonnet 5, Opus 5,
├──────────────────────────────────────┤  │ Fable 5, Opus 4.8, Opus 4.7, Opus 4.6, Sonnet 4.6
│ Effort                       High  ▸ │──── Low · Medium · High · Extra high · Max
│ Enable fast mode               ○     │  (unsupported efforts disabled, with the reason)
│   Bills usage credits (extra spend)  │
├──────────────────────────────────────┤
│ Max turns                     40     │
│ Reset to global default              │
└──────────────────────────────────────┘
```

- **Role rows** read "Strategist · Opus 5.5 · high · 40 turns", with a source tag (Built-in / Global / This competition) and the raise-confirmation rule.
- **Fast mode** is disabled with a reason tooltip when the model can't use it ("Fast mode: Fable 5.2, Opus 5.5 or Opus 5 only") or when the global switch is off ("Allow fast mode in Settings › Models first").
- **Picking an effort the model doesn't take** is impossible in the UI, and the service refuses it anyway.

### 4.6 Proto and API

New `hk-proto/src/models.rs` and methods in `methods.rs`:

```rust
pub struct ModelInfo { pub id: String, pub label: String, pub alias: Option<String>,
    pub featured: bool, pub efforts: Vec<String>, pub fast: bool, pub tier: u8, pub checked: bool }
pub struct ModelsList { pub models: Vec<ModelInfo>, pub aliases: BTreeMap<String, String>,
    pub fast_allowed: bool, pub fast_cap_usd_month: Option<f64>, pub fast_used_usd_month: f64, pub rev: String }
pub struct RoleRow { pub role: String, pub label: String, pub global_only: bool,
    pub effective: RoleCfgView,               // model, effort, max_turns, fast
    pub source: BTreeMap<String, String>,     // field → builtin | global | comp
    pub fixed: Vec<String>, pub note: String } // e.g. digester: ["max_turns"]
pub struct RolesView { pub slug: Option<String>, pub roles: Vec<RoleRow>, pub rev: String }
pub struct RolesSetParams { pub slug: Option<String>, pub role: String,
    pub model: Option<Option<String>>, pub effort: Option<Option<String>>,   // null = inherit
    pub max_turns: Option<Option<u32>>, pub fast: Option<bool>, #[serde(flatten)] pub m: Mutation }
pub struct FastAllowParams { pub allowed: bool, pub cap_usd_month: Option<f64>, #[serde(flatten)] pub m: Mutation }
```

| Method | Class |
|---|---|
| `models.list` | Read |
| `roles.get {slug?}` | Read |
| `roles.set` | Write, with `expect_rev` and `confirm` |
| `models.fast.allow` | Write, always confirms |
| `models.check` | Dispatch |

- `comp.settings.set` keeps accepting `roles` for old clients and routes them through the same validation.
- `model_rank` (`api/config.rs:55`) uses the catalogue's `tier`. Turning fast mode on always counts as a raise.

**Validation in `roles.set`:**
- the model is in the catalogue (an id or an alias);
- the effort is in that model's list;
- `max_turns` is 1–500: refused, no longer silently clamped (`api/config.rs:186`);
- fast mode follows §4.4;
- a field in `fixed` is refused;
- `slug` with a global-only role is refused.

## 5. Rendering in iced 0.14

### 5.1 The approach

Today every chart is a custom `Widget` drawing quads and text (`ui/chart_view.rs:1`), and the one curve is a hand-built mesh (`hk-ui/src/motion.rs:172`). The new visuals need Bézier curves, dashed and dotted lines and thousands of marks, so they use **iced's canvas geometry inside a custom widget**:

- **Enable `canvas`** on the exactly pinned iced (`=0.14.0`) in both `hk-ui/Cargo.toml` and `hk-app/Cargo.toml`. It brings lyon's tessellation through `iced_graphics`, with no other new crate. `Path` gives `bezier_curve_to`, and `Stroke` gives the dashes for the goal and share lines and antialiased 1.25 px lines.
- **A custom widget, not `iced::widget::canvas::Canvas`.** It holds a `canvas::Cache` per layer in its tree state and draws the cached geometry itself. The widget keeps everything the app already does in custom widgets: keyboard focus, the no-idle-frame tooltip (`hk-ui/src/tip.rs`), capture rules and cursor shapes.
- **Layers:**
  1. A static layer (edges, nodes, bands), cached and keyed on (data revision, layout generation, theme, zoom step).
  2. An interaction layer (hover ring, selection path, crosshair): small, redrawn each frame, never cached.
  3. Text, drawn with the renderer's `fill_text` like the chart does today (`ui/chart_view.rs:120`), so labels use Inter and stay crisp at every zoom. Only visible labels are drawn.
- **Pan without re-tessellation:** the cached geometry is drawn inside `renderer.with_translation(offset)`. Zoom is semantic (spacing changes, the stroke width doesn't), so a zoom step rebuilds the static layer, debounced to at most once per 50 ms while zooming.
- **First task of the viz milestone:** a one-hour check that cached geometry drawn under `with_translation` really pans without re-tessellating, measured by the bench (§5.5). If it doesn't hold, the fallback is the existing feathered `stroke_mesh` (`motion.rs:172`), with Béziers flattened to 16 segments and the mesh cached in widget state.

### 5.2 Components in hk-ui (reusable, no app or proto types)

| Module | What it is |
|---|---|
| `hk_ui::viz::scene` | A retained scene: nodes (id, rect, glyph, label), edges (Bézier or polyline, style, waypoints), lanes, bands, bars. A uniform-grid spatial index for hit-testing in O(1) per cell. |
| `hk_ui::viz::graph` | The widget: pan, zoom, fit, layered cache, tooltip overlay (the `tip.rs` state machine), keyboard navigation, `on_select(id)`, `on_hover(id)`, `on_open(id)`. Used by (a), (e) and (h). |
| `hk_ui::viz::lanes` | The lane widget: rows, time axis, bars, bands, hatching, a share line, virtualised rows. Used by (b) and (d). |
| `hk_ui::viz::layout` | Pure layouts: `tidy` (Buchheim–Jünger–Leipert), `pack_intervals` (greedy interval partitioning for slots), `bipartite` (barycentre ordering for (h)), `stack` (stacked bars). |
| `hk_ui::viz::glyph` | The status glyphs of §1.1, drawn as geometry. |
| `hk_ui::viz::axis` | Time and value ticks, moved from `chart.rs` (`nice_ticks` at `:418`, `t_ticks` at `:377`, `time_label` at `:455`) so every visual shares one axis. |
| `hk_ui::viz::strip` | Small multiples: the sparkline (moved from `ui/chart_view.rs:560`), the glyph strip, the meter bar, the funnel bar. |
| `hk_ui::viz::VizStyle` | Colours and sizes passed in, like `hk_ui::Style`. hk-ui stays theme-agnostic; the app builds it from `Tokens` (`theme.rs:48`). |

The app keeps the proto → scene builders (`hk-app/src/viz/{tree,timeline,score,compute,checks,discussions,tokens,orchestrator}.rs`), all pure and unit-tested, and the panes that place them.

### 5.3 Interaction

- **Hover:** a tooltip after 500 ms (`tip.rs:18`) with the exact numbers, never covering its target. Edges get a 6 px hit band.
- **Click:** opens the existing text detail through the existing messages (`RMsg::OpenExp`, the run picker, the gate).
- **Keyboard:** Tab focuses the visual. The arrows move between nodes (tree: parent, child, sibling; lanes: previous and next bar, row up and down). Enter opens. F fits, + and − zoom, 0 resets, / filters, Esc clears. Every key is listed in the cheatsheet and the keymap (`keymap.rs`).
- **Linked selection:** selecting a node selects its row in the Table view and in the ledger, and back. This delivers the v1.1 item "linked highlighting between the chart and the ledger" (docs/app-polish.md).
- **Live updates:** `exp.stage`, `ledger` and `comp` events mark a visual stale. It refetches with the existing per-topic stamps (`screens/mod.rs:8`), never on a timer. New data only appends, so the view doesn't jump.

### 5.4 Light and dark

Every colour comes from `Tokens` through `VizStyle`. Light uses the darker shades of the same hues (`chart::palette(false)`). Bands use `bg.raised`, and lines use `text.muted` at 55%. The existing contrast test (`theme.rs:667`) extends to every viz colour against both backgrounds: marks ≥ 3:1, label text ≥ 4.5:1.

### 5.5 Performance limits

| Measure | Budget | How it is held |
|---|---|---|
| Tree layout, 5,000 nodes | < 10 ms | Linear-time tidy tree; computed off the UI thread when > 1,000 nodes |
| Static layer rebuild, 2,000 visible nodes | < 8 ms | Only on data change, zoom step or theme change; culled to the viewport plus a margin |
| Pan and scroll frame | p99 < 6.9 ms | Cached geometry plus translation; at most 250 labels a frame |
| Lane rows | 7 days × 20 rows, at most 20,000 bars | Bars under 1 px merged; rows virtualised |
| Payload | < 1 MB per call | Compact rows; older experiments aggregated server-side past 5,000 |
| Idle | 0 frames | Spinners only while running, focused and allowed by reduce-motion |

### 5.6 Colour-blind test

A unit test in hk-ui applies the Machado et al. (2009) simulation matrices for deuteranopia, protanopia and tritanopia to every status colour. Every pair of statuses must either differ in glyph shape (checked for all pairs, so this always holds) or keep a CIEDE2000 ΔE ≥ 12 under all three simulations. Promoted against refuted is the pair to watch. The test runs for both themes.

## 6. Build plan

Each milestone ships alone. Sizes: **S** ≈ a day, **M** ≈ 2–4 days, **L** ≈ a week.

Tests follow the existing tiers. While iterating, run quick targeted tests: unit tests in the touched crate, plus that milestone's screenshots. The full suite runs once per release.
- **Unit:** pure models and layouts, as `chart.rs` and `compset.rs` are tested today.
- **API:** `harnessd/src/api/tests.rs`, for refusals and `NEEDS_CONFIRMATION`.
- **Proto:** round-trips in `hk-proto/src/tests.rs`.
- **e2e:** `.hks` scripts for write paths against an e2e instance, never the real service (`crates/hk-app/scripts/e2e/README.md`).
- **Screenshots:** new entries in `scripts/shots-restyle.list`, light and dark, from 137 on, rendered against `hk mock-serve`.
- **Benches:** `bench.rs` and `scripts/shots-results.sh`.

`scripts/demo_fixture.py` grows a synthetic competition with 150 experiments in 9 families, including refuted and blocked pivots, debug rounds, stage rows, a compute log, discussion entries and run metrics. Every screenshot and bench uses it.

| # | Milestone | Size | Files | Tested by |
|---|---|---|---|---|
| 1 | **Model picker and role resolution** (§4), the user's explicit ask; independent of every visual | M | `hk-proto/src/{models.rs,lib.rs,methods.rs}`; `harnessd/src/{roles.rs (new), model.rs, api/config.rs, api/mod.rs, daemon.rs, step.rs, discussions.rs, research/lane.rs, kickoff.rs, onboard.rs, engine.rs, ops.rs, tokens.rs, main.rs (hk models)}`; `hk-app/src/{compset.rs, ui/records.rs, ui/settings_view.rs, ui/overlays.rs (picker popover), screens/comp.rs (composer picker)}` | Unit: resolution order, alias mapping, fast-mode support table. API: unknown model, xhigh on Opus 4.6, fast on Sonnet 5.5, fast with the switch off, fast past the cap, max_turns 0 refused; fast and raises confirm. Engine: settings.json carries `fastMode` only when approved; a fast role that no longer applies runs without it and logs `fast_mode_skipped`. e2e: open the picker, choose Fable 5.2 and High, confirm. Shots: picker, More models, Effort submenu, fast-mode warning, light and dark. No live runs |
| 2 | **Missing configuration** (§3) | M | `hk-proto/src/lib.rs` (`CompSettings`, `LimitsPatch`, `ColabSetParams`, sessions and slots); `harnessd/src/{api/config.rs, limits.rs, colab.rs, gpu.rs, sessions.rs, daemon.rs, usage.rs, discussions.rs, model.rs, package.rs}`; `hk-app/src/{compset.rs, ui/records.rs, ui/compute_view.rs, ui/ledger_view.rs (jobs: GPU reserve)}` | API: every range in §3 refused out of bounds; raises confirm, lowers don't; `verify + build lanes ≤ CPU cap`; `cv` edits only open a gate; `colab.auto` refuses A100. Unit: compset parse for every new field. e2e: change lanes and audit salts with confirmation. Shots: settings sections |
| 3 | **Viz foundation** | M | `hk-ui/Cargo.toml`, `hk-app/Cargo.toml` (`canvas`); `hk-ui/src/viz/{mod,scene,graph,lanes,layout,glyph,axis,strip,style}.rs`; `hk-app/src/{theme.rs (viz_style), chart.rs, ui/chart_view.rs (new glyphs, shared axis), icons.rs + scripts/build_fonts.sh (git-fork, funnel)}` | First, the §5.1 translation check. Unit: tidy layout (no overlaps, deterministic, append-stable, 5,000 nodes < 10 ms), interval packing, hit-testing, CVD and contrast tests. Bench: a 2,000-node synthetic graph panned for 20 s, p99 < 6.9 ms, idle 0 frames. Shots: ledger chart (106, 71) re-taken with the new glyphs |
| 4 | **(a) Trajectory tree** and the Map pane | L | `hk-proto` (`ExpTree`, `exp.tree`); `harnessd/src/api/views.rs`; `hk-app/src/{app.rs (Pane::Map), viz/tree.rs, ui/map_view.rs (new), layout.rs (collapsed families), keymap.rs}` | Unit: outcome derivation from fixture rows (refuted, blocked, stopped, failure kinds), the champion path, auto-collapse. API: `exp.tree` on titanic and on the 150-exp fixture. Bench: the 150-exp tree and a synthetic 5,000. Shots: structure and time modes, a collapsed family, a tooltip, light and dark |
| 5 | **(c) Score progress** with frontier, medals and per-task lines | M | `hk-proto` (`Series` fields); `harnessd/src/{api/views.rs, ops.rs (frontier with medals), kjobs.rs (leaderboard download; allowlist), model.rs (State.frontier.medals, Comp.awards_medals, target_score), onboard.rs}`; `hk-app/src/{chart.rs, ui/chart_view.rs, ui/overview.rs}` | Unit: the medal table at the band edges (99/100, 249/250, 999/1000 teams), team counts from a fixture CSV, target derivation. The download gate applies to the leaderboard file. Shots: titanic and quantum charts with medal lines |
| 6 | **(b) Lifecycle timeline and (e) where it stopped** | L | `hk-proto` (`stages` names, `ExpStage.shard`/`kref`, `stages.range`, `Check`); `harnessd/src/{stages.rs, objstep.rs (build, verify, audit_shard, accept), lanes.rs, ops.rs (probe), sessions.rs and daemon.rs (wait), checks.rs (new), api/views.rs}`; `hk-app/src/{viz/timeline.rs, viz/checks.rs, ui/ledger_view.rs, screens/comp.rs (stage card), screens/comp_model.rs}` | Unit: `checks.rs` on fixtures (smoke gate fail, salt 6 fail, P(better) under the bar, audit invalid); the old→new stage-name map; the funnel counts. Shots: timeline 24 h and 7 d, the stop diagram for a holdout and an objective candidate, the inline stage card |
| 7 | **(d) Compute lanes and (g) tokens** | L | `harnessd/src/{compute_log.rs (new), sessions.rs, daemon.rs, colab.rs, retention.rs, tokens.rs (metrics cache), api/views.rs}`; `hk-proto` (`ComputeTimeline`, `usage.breakdown`); `hk-app/src/{viz/compute.rs, viz/tokens.rs, ui/compute_view.rs, ui/ledger_view.rs (jobs)}` | Unit: the log writer under concurrent writers (flock), backfill from jobs.jsonl, share steps with 1, 2 and 3 competitions. Bench: 7 days × 20 rows. Shots: Compute with two competitions contending, the Jobs pane, tokens by role and by model |
| 8 | **(f) Discussion insights** | S | `hk-proto` (`DiscussionEntry`, `DiscussionStatus`); `harnessd/src/{discussions.rs, api/views.rs}`; `hk-app/src/{ui/records.rs (Discussions tab), ui/overview.rs (badge)}` | Unit: superseded entries hidden; pinned marks; the Kaggle link built from ids only. Shots: cards and timeline, light and dark |
| 9 | **(h) Orchestrator view** | M | `harnessd/src/{daemon.rs (run tag in strategist_done and fresh_eyes_done), research/lane.rs, api/views.rs}`; `hk-proto` (`OrchRun`); `hk-app/src/{viz/orchestrator.rs, ui/map_view.rs}` | Unit: run→idea links, with time-window matching for old runs drawn dotted; the bipartite ordering reduces crossings on a fixture. Shots: the Orchestrator tab |
| 10 | **Glance summaries everywhere and the two questions** | M | `hk-app/src/{ui/overview.rs, screens/inbox.rs, screens/ideas.rs, screens/plan.rs, ui/records.rs, ui/objective_view.rs}` | Unit: each "safe" fact from fixture states (overage stop, GPU over pace, Colab over cap). Shots: Overview, Inbox, Ideas, Plan, Bank, Records, light and dark; re-take 02, 86, 102, 118 |
| 11 | **Polish and Visuals settings** | S | `hk-app/src/{settings.rs, ui/settings_view.rs, keymap.rs}`, cheatsheet | Settings round-trip; the cheatsheet lists the viz keys; zoom 100–200% shots (as 120–123) of the tree and lanes |

Order: 1 and 2 need no visuals and answer "lot of missing customizations on config" and "the model thing" first. 3 is the base for 4–10, which can then ship in any order. 4 (the user's reference image) comes next.

## Not in this design

- Moving or merging screens or panes beyond adding the Map pane and two tabs: the user likes the organization.
- A chart library, custom chart types, chart image export or user-chosen colours (docs/app-polish.md "Rejected as bloat").
- Automatic fast mode, automatic model upgrades, or anything that runs a model or a Kaggle job to fill a visual.
- Changing the running service: everything here is built, tested against fixtures and the mock or e2e instance, and installed later by the user.
