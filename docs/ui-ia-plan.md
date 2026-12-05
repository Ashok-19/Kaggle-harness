# UI information architecture overhaul: plan

Status: revised 5 Dec with the owner's answers and a design critique (§R, which wins over §0–§10 where they differ); being implemented step by step (§R.5). It covers review row **UI** and item **U0** in [review-2026-12.md](review-2026-12.md).

**The problem.** The owner finds the app messy: too many things compete for attention. Today every screen carries:
- a 20-target title bar: the mode switch, 8–9 pane icons, Pause all and the window controls;
- six sidebar nav rows;
- nine right panes that can open over any screen;
- four global screens that each repeat a competition picker or a cross-competition view.

**The user.** One solo competitor. They check in 2–4 times a day on 2–4 competitions and want three answers, in this order:
1. Does anything need me?
2. How is each competition doing?
3. Show me one competition in detail.

**The rule for this plan.** Every current surface gets a named new home in §1. Nothing is dropped silently: where something goes away, §1 says why and where its function now lives.

---

## R. Revision 2 (5 Dec): owner answers and design critique

This section **supersedes** anything in §0–§10 that it contradicts. §7 (migration) and §10 (questions) are rewritten below; §8 is extended.

### R.1 Owner answers

| Question | Answer | Effect on the plan |
|---|---|---|
| Q1 default tab | The first open of a competition lands on **Progress**; after that it reopens the last tab used | `CompView.tab` per competition, default Progress |
| Q2 side-by-side transcript + ledger | Live keeps a slim, toggleable **Recent results** rail: the last few experiments with score and status; a click opens the detail drawer | `CompUi.rail` (persisted as `CompView.rail`), built from `comp_model::recent_results`, the data the view menu already lists |
| Q3 research lane | A sub-view inside Ideas & Plan | The existing Research tab of `ideas::pane` stays where it is |

### R.2 Critique points and what the plan does with them

| # | Critique | Resolution |
|---|---|---|
| 1 | No one-click Apply in the Overview strip; Veto may be one click; show the pending "applies in N s · Undo" state | **Accepted.** Strip rows offer **Veto** (it reduces autonomy, so one click is fine) and **Review ›** (opens Needs you on that card with the bet, gain, why and evidence). A row whose decision is waiting out its undo window shows "Approved · applies in 12 s · Undo", the same state as `comp::gate_box` (comp.rs:625–630). |
| 2 | The competition's strip collapses to one line and expands on click or on Live | **Accepted.** Off Live: one line, "7 decisions · next: Plan change, 3h ›", which expands on click (`CompUi.strip_open`). On Live: expanded to today's next-step box (the first gate + "+N more"). |
| 3 | Panes work outside competitions today (ui/screens.rs:72–73 fall back to `tslug`); "Detail ›" must open for any experiment from Needs you and Overview | **Accepted.** The experiment drawer is a global overlay over any route. `open_exp` no longer navigates; it opens `Drawer::Exp` wherever you are. |
| 4 | Key "since you last looked" to leaving Live, not leaving the competition | **Accepted.** `comp::remember` and `comp.seen` run when Live stops being shown (tab switch, competition switch or route change while on Live); a visit that never opens Live does not mark the transcript seen. |
| 5 | Needs you also counts service failed / version mismatch, a competition idle > N hours, repeated kernel failures, GPU quota exhausted | **Accepted**, app-side from data the app already has, so there is no protocol change. Service: `ServiceState::{Failed, VersionMismatch}`. Idle: approved, not paused or closed, not running, last activity more than `IDLE_ALERT_H = 6` hours ago. Repeated failures: `errors_24h >= 3` or `broken`; the summary has no per-kernel failure count, so this is the honest proxy. Quota: Kaggle GPU used ≥ total. These are "alerts" with a one-line reason and one action each (Open logs, Open the competition, Activity); they count in the badge. |
| 6 | Defer the kanban→list rewrite; drop `Place` `/sub` paths and new `--show` flags; stage Compute (Settings › Compute first, a minimal Activity sheet) | **Accepted.** Ideas & Plan hosts `ideas::pane` and `plan::pane` as they are; the list is a later step if time allows. Route keys gain only `comp:<slug>/<tab>`; no `/sub`. No new `--show` values: `--show exp:…` and `diff:…` already open the detail, which now lands in the drawer. Settings › Compute lands first; the sheet starts as meters, workers, occupancy and quota only. |
| 7 | Overview card: one line when healthy; expand on click or when unhealthy; use the target when the public top 3 is degenerate | **Accepted.** One line: status, name, phase, days left, champion LB (else holdout), Δ to the top 3 with an arrow against the value at your last look, "running" or "idle Xh". Expands (today's card) on a chevron click or when unhealthy (broken, errors in 24 h, paused for a non-user reason, idle alert, an open gate). Degenerate top 3 (≥ 0.9999 on a higher-is-better metric, ≤ 1e-9 lower-is-better, overview.rs:193–196): "to target" against `GlanceRow.target`, else nothing. |
| 8 | Strip ordering by deadline; no buttons on irreversible decisions; overdue in warning colour; "All clear · next deadline …"; the service-down state on every tab; archived as one line | **Accepted.** The strip uses `inbox_order` (held, then due, then newest); irreversible kinds get only "Review ›"; a due time passed or under 1 h is drawn in `tk.warn`. When nothing waits, Overview shows "All clear · next deadline titanic in 12 d". Every competition tab shows `service_empty` when not connected and there is no data. Archived is one muted line under the tabs. |
| 9 | layout.json migration: layout.rs:82 wipes everything on one bad enum value; parse new fields leniently; resolve the `right_pane` contradiction; note app.rs:893 and app.rs:813–815 | **Accepted.** New per-competition fields are plain strings (`tab: Option<String>`, parsed with a fallback), so an unknown value can never fail the whole file; a test loads a layout with `"tab": "nonsense"` and checks the drafts survive. `right_pane` stays a read-only migration input during the transition: `set_pane` (app.rs:893) stops writing per-competition panes, and `go` (app.rs:813–815) stops restoring them; once `Pane` is gone, the fields stay readable but are never written. |
| 10 | `App::visible()` must cover `list_len`/`list_open` (app.rs:827–861, which opens `Pane::Gates`), `compute_view::adaptive`, `r_subscription`; gate `wanted()` and `Watch` by tab | **Accepted.** `list_open` on Needs you opens the competition with its strip expanded; the adaptive line and the polling read `visible()`. `screens::wanted` asks for `Log`/`Runs` only on Live (and the rail); `Cmd::Watch(slug)` is sent when Live is shown and `Watch(None)` when it is left, so Progress never streams the transcript. |
| 11 | Overview strip ticks at minute resolution; 1 s only on Needs you and in an undo window | **Accepted.** `screens::tick_every` gives 60 s for Overview/strips with a due time, 1 s only when Needs you is open or a decision is pending; 0 frames otherwise. |
| 12 | Steps 2–7 must not double-host the ledger (shared `RState.detail`) | **Accepted.** From the step that adds the tabs, the title-bar pane icons whose content has a tab (Ledger, Trajectories, Objective, Ideas, Plan, Jobs, Records) are gone; only Gates and Compute stay until their steps. |
| 13 | keymap.rs:307–360 refuses user bindings that conflict with new defaults | **Accepted.** New defaults (`g n`, `g l`, `g m`, `g t`, `g p`, Ctrl+Tab) are "soft": dropped when a user binding conflicts, before the refuse loop runs. Test: a user file binding `g t` keeps the user's binding with no problem reported. |
| 14 | Verification list | Adopted as §R.4. |

### R.3 Migration steps (replaces §7)

Type-check only, on this machine: `CARGO_TARGET_DIR=… nice -n 19 cargo check -j 1 -p hk-app -p harnessd --tests`. Tests, builds, screenshots and benches run later on a remote box. One commit per step, each compiling.

| # | Step |
|---|---|
| 0 | U0 (§0). |
| 1 | Competition tabs (Progress · Ideas & Plan · Live · More) hosting the existing pane content; `CompTab` per competition (lenient layout field); `Visible` covering data reads, `wanted()`, `Watch`, list keys, polling; "since you last looked" on leaving Live; Live's Recent results rail; title-bar icons for tabbed panes removed. |
| 2 | The experiment drawer: a global overlay from any route; `open_exp` stops navigating. |
| 3 | Needs you (rename + alerts), the Overview strip and one-line cards, the competition's collapsed strip; the Gates pane and `gates_dock` go. |
| 4 | Settings › Compute and a minimal Activity sheet from the sidebar meters; `Route::Compute` and the Compute pane go. |
| 5 | Shell cleanup: `Pane`, the right-pane host, the mode switch and `Route::Ideas` go; sidebar order (Needs you, Overview, competitions, New, footer gear); keymap (soft defaults) and palette. |
| 6 | (If time) the Ideas list rewrite. |

### R.4 Verification still to run (remote box)

- `cargo test -p hk-app -p harnessd` (new tests listed per step in the commit messages and in §R.5).
- Screenshots, dark and light: Overview all clear / 3+ decisions / service down / a stalled competition; Needs you with the drawer open; each competition tab with the collapsed strip and with the drawer; the Activity sheet; Settings › Compute; 1100 px and 150 % zoom.
- Click counts: approve a plan change ≤ 2 from Overview (Review › → Apply now); Δ to the top 3 for every competition: 0 clicks on Overview; open an experiment diff ≤ 3 (Progress → row → Diff).
- Persistent chrome targets ≤ 14 (title bar + sidebar, without competition rows).
- Idle bench: 0 frames on Overview, with and without a due plan diff on screen.
- `wanted()` assertions per tab; legacy layout and keymap fixtures load.
- e2e: `smoke.hks`, `errors.hks`, `live/*.hks` (`nav inbox` still parses as a legacy key).

### R.5 Implementation status (5 Dec, branch worktree-agent-a7258248c461e373c)

Type-checked after every step (`cargo check -p hk-app -p harnessd --tests`); **not built, not tested, no screenshots taken** (that runs on the remote box, §R.4).

| Step | Commit | What landed | Tests added or changed |
|---|---|---|---|
| 0 U0 | 1134623 | `gates_model::{auto_applies, due_line}`; inbox card, competition gate box and Slack say "Deadline in … · nothing is submitted unless you approve" for final picks; doc comments on `GateView.due` | `gates_model::final_picks_never_decide_themselves`, `slackfmt::final_picks_never_say_they_apply_by_themselves` |
| 1 tabs | b2a9f21 | `CompTab`, `ProgressMode`; tab bar with the one-line status; Progress (Ledger & chart / Trajectories / Objective), Ideas & Plan (plan + the existing ideas pane), Live (as before + Recent results rail), More (Jobs & quota, the records sections, Inspect prompt); first visit Progress then last tab (lenient `CompView.tab`); `App::shown_panes`/`live_shown` drive `r_show`, `wanted`, `tick_every`; Watch only on Live; "since you last looked" on leaving Live; the title-bar icons of tabbed panes go | `competition_tabs_and_the_watch`, `layout::unknown_tab_values_keep_the_rest_of_the_file`; `reads_follow_topic_stamps` (Progress reads no log), seen/run-picker/worker tests switch to Live, objective test |
| 2 drawer | 09ab1b2 | `ledger_view::detail_drawer`, a global overlay; `open_exp` never navigates; Esc / Ctrl+W close, Ctrl+Shift+E widens; "Transcript ›" opens the run in Live | `experiment_drawer_opens_anywhere` |
| 3 decisions | c26d56d | `Route::NeedsYou` (legacy key `inbox`); `screens::needs` (alerts: service failed or other version, idle > 6 h, ≥ 3 errors in 24 h or broken, GPU quota used up; kickoffs; badge count); `screens::strip` (Overview rows: Veto + Review, Review only for irreversible kinds, held state with Undo, warning colour under 1 h, "See all"; "All clear · next deadline …"; competition one-line strip off Live); Overview one-line cards (expand on chevron or when unhealthy; gap to top 3, or to the target when the top 3 is degenerate; arrow against `CompView.gap_seen`); "Not connected" line on every tab; minute ticks except Needs you and undo windows; the Gates pane goes | `needs_you_counts_alerts`, `strip_review_and_clock`, `overview_gap_falls_back_to_the_target` |
| 4 compute | 3a5314e | Settings › Compute (`compute_view::config`), the Activity sheet (`compute_view::activity`) from the sidebar meters and the throttled line, polling only while open; `Route::Compute` and the Compute pane go; the duplicate Research payoff section goes | `activity_sheet_polls_only_while_open`; Colab test uses Settings › Compute |
| 5 shell | 69f4dbb, 0fe69c6 | No mode switch, no pane icons, no right-pane host (`right_pane` read-only in layout.json); `Route::Ideas` goes (`nav.ideas` opens the tab); sidebar order Needs you, Overview, competitions, New competition, footer with the gear; new actions `comp.tab.{live,more,next,prev}`, `progress.tree` with soft defaults (g l, g m, g t, g p, g n, Ctrl+Tab, Ctrl+Shift+Tab) | `keymap::new_defaults_yield_to_user_bindings`; route round-trip with legacy keys |
| 6 ideas list | see git log | The 4-column kanban becomes one list: a single "+ Add idea" bar; status chips with counts (Queued by default, Running, Done, Rejected, Dead ends = the tombstones) plus the source filter; each row shows the priority, the full idea text (never clipped), why, reason, id, source, family and age. Actions: ↑ / ↓ priority and Edit (your own queued ideas: what the service allows), Run now (the Step question prefilled with this idea), Withdraw (the veto), the experiment it became. Directions are a foldable section, Research a sub-view ("Research lane ›" / "‹ Ideas"). The filter is remembered per competition (`CompView.ideas_filter`, parsed leniently); `--tab` and the e2e `tab` step accept the filter names and the old board, tombstones, directions and research; a palette idea pick opens its filter with the row highlighted. The service has no "promote": Run now and the priority arrows are the ways to move an idea up | `ideas_model::list_filters` (replaces `board_columns`), `ideas_list_filters_and_actions`; the layout lenient-parse test covers the filter |
| scripts | f0d55e9 | Screenshot lists open the tab for old side-pane rows, Live for transcript rows; `screens_smoke.sh` and the bench layouts follow; `smoke.hks` asserts `comp_tab == more` and `route == needs` | — |

**Deferred, with reasons:**
- ~~**The Ideas list rewrite (step 6).**~~ Done after the merge into review-wave1: see step 6 below.
- **Click coordinates in `shots-results.sh`** (sections 2, 3, POLISH) predate the tabs and must be read again with `DISCOVER=1` on the remote box.
- **Palette entries per mode.** Objective mode is reachable from the Progress segmented control and the view menu, but has no palette action of its own; the four tabs, Trajectories, Ideas & Plan, More, Activity and Settings › Compute all do.
- **The drawer's Transcript tab** became a "Transcript ›" link that opens the run in Live (a pinned past run), rather than a fourth tab inside the drawer: a second transcript view would mean a second stream.

---

## 0. U0 finding: final picks never decide themselves

**Verdict: the review is right.** The "Decides itself in 2d 19h" text is false. Final picks can never be submitted or decided without the user.

The service side, `crates/harnessd/src/daemon.rs`:
- `final_pick()` (≈788–835) opens the gate at T-72h. Its gate data:
  - `due` is the **final deadline** `fd`;
  - `default` is `"none: never submitted without your approval"`;
  - the summary says "Nothing is submitted unless you approve".
- From T-24h it only sends **reminders**: `final_ping_due`, then the `final_pick_reminder` event and a Slack/desktop ping.
- `apply_due_plan_diffs()` (≈592) is the only code that acts on a `due` time, and it looks only at `kind == "plan_diff"`.
- `finals_expired()` (≈840) runs when the deadline passes with the gate still open. It **rejects** the gate ("nothing was submitted"), logs `finals_unanswered` and pings the user.
- `safety_tests.rs:149–188` covers this path.

**Where the wrong text comes from.** `GateView.due` is copied from `data.due` for every gate kind (`api/gates.rs:103`). The `hk-proto` doc comment (`lib.rs:1062`) and the app's `GateVm.due` comment (`gates_model.rs:22`) both describe it as "auto-apply / deadline time", which mixes the two meanings. Three places render it as an auto-decision:

| Where | What it says for final picks |
|---|---|
| `crates/hk-app/src/screens/inbox.rs:93–97` (`gate_card`) | "Decides itself in {cd}". Tooltip: "Applies if you don't decide at …" |
| `crates/hk-app/src/screens/comp.rs:633–636` (`gate_box`, the competition's gate dock) | "Applies in {cd}". Tooltip: "Applies by itself at … unless vetoed" |
| `crates/harnessd/src/slackfmt.rs:566–567` (Slack gate message) | "Applied {when} if you don't decide." |

**Fix.** This is independent of the IA work and lands first, as wave-1 item U0.
1. Add `pub enum Due { AutoApply(String), Deadline(String) }` to `gates_model`. `gate_vm` sets `AutoApply` only for `plan_diff` and `Deadline` for any other gate that carries a `due`. The kind-to-meaning mapping lives in this one place.
2. Add `gates_model::due_line(&GateVm, now, clock12) -> Option<(String, String)>` for the text and the tooltip. `inbox::gate_card` and `comp::gate_box` (later, the decision strip) both use it, so the wording can no longer drift between them.
   - `AutoApply`: "Applies in 3h 11m" / "Applies by itself at 14:00 unless you veto".
   - `Deadline`: "Deadline in 2d 19h" / "Kaggle's final deadline at 14:00. Nothing is submitted unless you approve. Unanswered, the gate closes at the deadline and Kaggle picks by its own rule."
3. Slack (`slackfmt.rs:567`): "Deadline {when}. Nothing is submitted unless you approve. Then tick both on the Kaggle website."
4. Fix the doc comments on `GateView.due` (`hk-proto`) and `GateVm.due`.
5. Tests:
   - a `gates_model` unit test: a `final_pick` gate with `due` gives a line starting "Deadline in" and containing neither "itself" nor "Applies"; a `plan_diff` gate still gives "Applies in";
   - a `slackfmt` test: the `final_pick` message contains no "Applied".

No protocol change is needed. The inbox order (`inbox_order`, by `due`) stays correct, because a deadline is still a good sort key.

---

## 1. Inventory: every current surface and where it goes

### 1.1 Chrome

| Today | Where (file) | New home |
|---|---|---|
| Title bar: palette ⌘, sidebar toggle, back, forward | `shell::titlebar` | Kept as they are |
| Title bar: **Overview \| Competition** segmented switch | `shell::mode_switch` | **Deleted.** The sidebar's Overview row and competition rows do the same job. |
| Title bar: competition title + phase + Paused/Archived + ⌄ Actions menu | `shell::titlebar` | Kept. It is now the only centre element. |
| Title bar: **pane icons** (Ledger, Trajectories, Ideas, Plan, Jobs, Gates, Compute, Objective*, Records) | `shell::titlebar`, `Pane::ALL` | **Deleted.** Each pane's content moves into a competition tab (rows below). |
| Title bar: Pause all / All paused | `shell::titlebar` | Kept: it is the one global emergency control |
| Window controls | `shell::titlebar` | Kept |
| Sidebar nav: Overview | `shell::sidebar` | Kept (second row) |
| Sidebar nav: Inbox (badge) | `shell::sidebar` | Renamed **Needs you** and moved to the first row. The badge counts gates, waiting kickoffs and the overage stop. |
| Sidebar nav: Ideas | `shell::sidebar` | **Deleted** as a global screen. It becomes Competition › Ideas & Plan. |
| Sidebar nav: Compute + the adaptive "Throttled…" line | `shell::sidebar` | **Deleted.** The configuration moves to Settings › Compute; the live view moves to the Activity sheet; the throttled line moves to the sidebar footer under the meters. |
| Sidebar nav: Settings | `shell::sidebar` | Moved to a gear in the sidebar footer, next to the service pill |
| "+ New competition" (kickoffs-waiting badge) | `shell::sidebar` | Kept, under the competition list |
| Competition groups (Pinned / Competitions / Finished / Archived), rows with marks, ⋯ menu, rename, Alt+↑/↓ | `shell::push_group`, `comp_row` | Kept as they are |
| Account row: service pill + menu, Claude 5h/7d meters, Kaggle GPU quota, running ops, Slack-held line, overage line, fetch error + Retry, failed-service log tail + Restart, version mismatch + Upgrade | `shell::account_row` | Kept as the **sidebar footer**, made compact: one meters line. Clicking the meters opens the **Activity sheet**. The other lines show only when their condition holds, as today. |
| Right-pane host: resize handle, expand to full width, close, slide animation, stale-data line | `shell::right_pane`, `Drag::Right` | **Deleted** as a general host. It is replaced by one **drawer** (right slide-over: experiment detail and the prompt inspector) and one **sheet** (Activity). Both reuse the slide motion and the `records::drawer` overlay pattern. |

### 1.2 Routes (main screens)

| Today | New home |
|---|---|
| `Route::Overview`: per-competition cards (status, phase, metric, Champion/LB/Gap/Experiments/Last 24h/Gates stats, sparkline + glance strip, phase timeline, "since you last looked", activity line) and the overage callout | **Overview**, kept as the default screen. It gains a conditional "Needs your decision" strip at the top. Each card gets simpler: the Gates stat goes (gates are in the strip), Experiments moves into the stat tooltip line, and the timeline collapses to "Explore · 12 d left" plus a thin bar. |
| `Route::Inbox`: gates from every competition, J/K/A/R/Enter, final picks side by side, undo | **Needs you** (`Route::NeedsYou`). The same gate cards and keys. It adds a competition filter, waiting kickoffs and the overage stop. |
| `Route::Ideas`: competition picker, tabs Board (4-column kanban) / Directions / Research (Questions, Papers, Claims, Ideas, Payoff) / Tombstones, add idea, source filter, edit, withdraw | **Competition › Ideas & Plan** (§3.5). The picker goes because the screen is per-competition. The kanban becomes one list with status chips. Tombstones become the "Dead ends" status. Directions become a section. Research becomes a sub-view. |
| `Route::Compute`: Live workers, Default profile, Time windows, Temporary override, Battery, Live occupancy, Concurrency, Colab, Claude usage pacing, Tokens by role, Research payoff | Split. **Settings › Compute** (new page) gets Default profile, Time windows, Temporary override (setting it), Battery, Concurrency, Colab and Claude usage pacing (its configuration). The **Activity sheet** gets Live workers, Live occupancy, the usage readings, the override status with "End override now", the adaptive state and Tokens by role. Research payoff exists twice today; only the copy in Ideas & Plan › Research › Payoff (`ideas::r_payoff`) stays. |
| `Route::Settings` (pages General, Appearance, Notifications, Models, Keyboard, Data, Service, Setup; search; highlight) | Kept, plus the new **Compute** page. Search still covers the schema rows; the Compute page is reached from the palette and from the Activity sheet. |
| `Route::Comp(slug)`: header line, run picker, find, F8, copy, view menu, transcript, stage card, activity line, workers, gate dock, composer, Ask dialog, kickoff flow while in kickoff | **Competition** with tabs. The transcript and everything under it become the **Live** tab. The header line moves to the tab bar row. The gate dock becomes the competition's **decision strip** under the tab bar, shown on every tab. The kickoff flow is unchanged: a full page with no tabs. |
| `Route::Kickoff`, `Route::Setup` | Unchanged |

### 1.3 Right panes

| `Pane` | Content | New home |
|---|---|---|
| `Ledger` "Ledger & chart" | funnel header, CV vs LB chart (24h/7d/All, Display), filter, columns, presets, copy/export, virtual table, selected-row footer; the experiment **detail** (Summary/Diff/Solution) replaces the table | **Progress** tab, Ledger mode, full width. The detail moves into the **experiment drawer** and gains a 4th tab, *Transcript*: the run picked through `RunPick` for that experiment, read-only. |
| `Map` "Trajectories" | trajectory tree (Graph/Table, zoom, families) | **Progress** tab, **Tree** mode. Clicking a node opens the experiment drawer. |
| `Objective` | goal, per-task bank, champions, dead ends, shared tools, assemble/probe/ingest/drift/reverify | **Progress** tab, **Objective** mode (only when `scorer == exact_objective`) |
| `Ideas` | the same content as the Ideas route, stacked | **Ideas & Plan** tab |
| `Plan` | current plan, versions, pending diffs with Veto/Apply and the countdown | **Ideas & Plan** tab, Plan section at the top |
| `Gates` | this competition's open gates | The competition's **decision strip**, plus Needs you filtered to this competition ("+N more ›") |
| `Jobs` | Kaggle GPU quota + pacing, GPU ledger, this competition's jobs | **More › Jobs** (this competition's jobs, with a one-line quota). The quota detail and the GPU ledger, which are global, move to the **Activity sheet**. |
| `Compute` (summary pane) | in force, live workers, usage, "Open Compute" | **Deleted.** The Activity sheet is this, opened from the footer meters. |
| `Records` | tabs Digest, Event log, Facts, Audits, Git, Sources, CV & package, Settings (competition settings + notes); Inspect-prompt button | **More**. Audits, CV & package and Settings each become a top-level More section. Digest, Event log, Facts, Git and Sources go under **More › Records**. Inspect prompt becomes a More item and a palette action; it opens the drawer. |

### 1.4 Overlays and menus

These stay, with the noted changes:
- palette (Ctrl+K);
- cheat sheet;
- confirm dialog;
- logs and report dialogs;
- the drain panel;
- toasts;
- the competition ⋯ menu. Its "Competition settings…" item now opens More › Settings;
- the service menu;
- the Actions menu (title ⌄ and composer `+`);
- the Ask dialog;
- the view menu. Its "Objective" item becomes "Open Progress › Objective";
- the model picker;
- the Inspect-prompt drawer, which becomes `Drawer::Prompt`.

---

## 2. The new navigation model

```
Sidebar (always)                 Main area (one screen at a time)
─────────────────                ─────────────────────────────────────────────
● Needs you   [n]          →     Needs you            (all decisions, J/K A/R)
▦ Overview                 →     Overview (default)   (strip + one card per comp)
Competitions ⌄                   Competition: tabs
  ⟳ titanic                →       Progress │ Ideas & Plan │ Live │ More
  ◌ s5e3                           └ drawer (right slide-over): experiment / prompt
Finished › / Archived ›
+ New competition          →     Kickoff
─────────────────
◉ Running ⌄           ⚙    →     ⚙ Settings (incl. the new Compute page)
5h ▬▬▭ 76%  7d ▬▭ 61%  ›   →     Activity sheet (slides over main from the sidebar edge)
```

- **Levels.** There are two levels only: a sidebar destination, then a competition tab. Within a tab there is at most one mode switch (Progress: Ledger/Tree/Objective) or one section list (More).
- **Transient layers.** There are two: the **drawer** (detail of one thing, right side) and the **Activity sheet** (live machine state). Esc or Ctrl+W closes the top layer. A transcript link to an experiment, or Detail › on a gate, opens the drawer **over the current tab**, without switching tabs. This keeps "watch Live and glance at a result" possible without the old side panes.
- **Tab memory.** Each competition remembers its tab, Progress mode and More section (`layout.comps[slug]`). Ctrl+1..9 opens a competition on its remembered tab. A competition opened for the first time starts on **Progress** (open question Q1).
- **Decisions on two surfaces.** One competition's decisions show in its strip; every decision shows in Needs you. Overview shows the strip only when something is waiting (at most 3 rows, then "See all ›").

---

## 3. Wireframes

All at 1600×960 logical, dark. The sidebar is 300 px.

### 3.1 Shell

```
┌──────────────────────┬─────────────────────────────────────────────────────────────────┐
│ ⌘  ▢  ‹  ›           │ titanic · Explore ⌄                          ⏸ Pause all  ─ □ ✕ │
├──────────────────────┼─────────────────────────────────────────────────────────────────┤
│ ● Needs you       3  │                                                                 │
│ ▦ Overview           │                                                                 │
│                      │                                                                 │
│ Competitions ⌄       │                       (one screen)                              │
│  ⟳ titanic  2 0.8436 │                                                                 │
│  ◌ s5e3     • 0.9120 │                                                                 │
│ Finished ›           │                                                                 │
│ + New competition •1 │                                                                 │
│                      │                                                                 │
│──────────────────────│                                                                 │
│ ◉ Running ⌄       ⚙  │                                                                 │
│ 5h ▬▬▬▭ 76% 7d ▬▬▭ 61%›                                                                │
│ GPU 7.5 / 30 h       │                                                                 │
│ Throttled: you're busy (only when adaptive)                                            │
└──────────────────────┴─────────────────────────────────────────────────────────────────┘
```

**Title bar: ~9 persistent targets (≈20 today).** Off a competition screen, the title shows the screen name with no ⌄.

### 3.2 Overview (default)

```
Overview                                       2 competitions · 1 running
(overage callout, only when stopped)
┌ Needs your decision · 3 ───────────────────────────────────────────────────┐   ← only if n > 0
│ Final picks · titanic · deadline in 2d 19h                    Review ›      │
│ Plan change · titanic · applies in 3h 11m           [Veto]  [Apply now]     │
│ Kickoff · house-prices · interview waiting                    Open ›        │
│                                                   See all in Needs you ›    │
└─────────────────────────────────────────────────────────────────────────────┘
┌ ⟳ titanic · Explore · 12 d left ───────────────────── accuracy · higher ↑ ┐
│ Champion 0.8436   LB 0.8014   Gap to top 3 0.1986   Last 24 h 3          │
│ ╱‾‾‾‾‾╱‾‾‾  best so far · top 3 1.0000     ■□□■□□  last 6: 2 promoted …   │
│ ⁘ smoke kernel on Kaggle · 2m 14s                                        │
│ Since you last looked: 2 experiments, 1 gate                             │
└───────────────────────────────────────────────────────────────────────────┘
┌ ◌ s5e3 · Onboard ── … ───────────────────────────────────────────────────┐
```

- Clicking a card opens the competition on its remembered tab.
- A one-click strip row (Veto, Apply now) uses the same `GMsg` as today. Irreversible kinds (submit, final picks) never get one-click buttons in the strip: they show only "Review ›", which opens Needs you on that card.

### 3.3 Needs you

```
Needs you                                   3 waiting          [All competitions ⌄]
(read-only callout when mock or disconnected)
(overage stop callout + "Clear overage stop", when set)
Kickoffs waiting on you
  house-prices · interview round 2 · 3 questions                         Open ›
Decisions
┌ Final picks · titanic · 20h ago · Irreversible           🕑 Deadline in 2d 19h ┐
│ Rule: best holdout + least-correlated strong candidate …                      │
│ Pick 1 e0004 │ Pick 2 e0006   (side by side, Detail › opens the drawer)       │
│ Submit these as your final picks?                     [Reject]  [Approve]     │
└───────────────────────────────────────────────────────────────────────────────┘
┌ Plan change · titanic · 3h ago                           🕑 Applies in 3h 11m ┐
│ … Open the plan ›  (→ titanic › Ideas & Plan)                                 │
```

The keys are unchanged: J/K, A/R, Enter, Ctrl+Z.

### 3.4 Competition › Progress

```
 Progress   Ideas & Plan   Live ⁘   More        Champion 0.8436 (e0004) · LB 0.8014 · 6 experiments
 ────────
┌ 1 decision · Plan change · applies in 3h 11m · "Make WCG+gender rules the base…"  [Veto] [Apply now] ┐
 [Ledger │ Tree │ Objective*]                                          24h  7d  All   Display ⌄
 ┌ CV vs LB chart, full width, 260 px ───────────────────────────────────────────────────────────┐
 └────────────────────────────────────────────────────────────────────────────────────────────────┘
 151 runs · 120 scored · 9 promoted · 16 refuted …      (funnel)
 Filter: exp, idea, notes…   6 rows                                  Filter ⌄  ▥  ⋯  ⟳
 Exp     Time       Status   Holdout   Δ champion   LB       Family        Idea
 e0006   Sat 14:57  Scored   0.8436    ±0           —        gbdt/7454…    Keep WCG+gender …
 e0004 ♛ Sat 11:40  Scored   0.8436    Champion     0.8014   —             Replace the GBM …
                                                        ┌ e0006 · Not accepted ─────────── ⤢ ✕ ┐
                                                        │ Summary  Diff  Solution  Transcript │
                                                        │ holdout 0.8436 · ±0 · P(better) 0.50│
                                                        │ …                                   │
                                                        └─────────────────────────────────────┘
```

- **Tree mode** is today's Trajectories graph/table, full width.
- **Objective mode** shows only for exact-objective competitions.
- The drawer is 560 px by default and can be resized. ⤢ expands it to the main area's full width (Ctrl+Shift+E).

### 3.5 Competition › Ideas & Plan

```
 Progress   Ideas & Plan   Live   More
 (decision strip)
 Plan ─────────────────────────────────────────────────────────────── v7 · 21h ago · History ›
 Bet: Make WCG+gender rules (e0004) the base; only touch residual passengers …
 Kill criterion: …
 Pending change · applies in 3h 11m: "Keep WCG as the base and fit a small GBM …"  [Veto] [Apply now]
 Directions · 3 ⌄                                                                   + Add
   No external data · hard · enforced by lint
   …
 Ideas ────────────────────────────────────────────────────────────────────────────────────
 [ A new idea for the queue (what to change, and why it should help)…   P2 ⌄ ]  [Add]
 Queued 7 · Running 1 · Done 3 · Rejected 3 · Dead ends 4      Source: All ⌄   Search…
 P1  i0010 · strategist · 51m    Residual GBM on adult males and solo females …   Edit  Withdraw
 P2  i0001 · you · 1d            Try a soft-voting ensemble of …                  Edit  Withdraw
 ⟳   i0014 · auditor · 13m       Rerun e0004 under a group split …                       e0007 ›
 ─────────────────────────────────────────────────────────────────────────────────────────
 Research lane ›   3 questions open · 12 papers · payoff +0.004      (opens the Research sub-view)
```

- **The list.** Status chips filter the list; more than one chip can be on, and the default is Queued + Running. Each chip shows its count, which replaces the kanban's column counts.
- **Rows.** A row is one line; clicking it expands the "Why" and "Reason" lines.
- **Dead ends** are today's tombstones.
- **Research.** The Research sub-view has today's five tabs (Questions, Papers, Claims, Ideas, Payoff) behind a "‹ Ideas & Plan" back link.

### 3.6 Competition › Live

```
 Progress   Ideas & Plan   Live ⁘   More            Live ⌄   🔍  ↓  ⧉  Normal ⌄
 Since you last looked: 1 gate waiting
 (decision strip)
            transcript (centred column, unchanged)
            ┌ ✓ Worker ✓ Lint ⟳ Smoke ○ Full ○ Score ○ Audit        Detail › ┐
            ⁘ smoke kernel on Kaggle · 2m 14s
            workers…
            ┌ +  Try a k-NN on the WCG residual set                        ↑ ┐
              Idea   Message strategist
```

- **The ⁘ dot on the tab.** It marks a live run, using the same rule as `activity_line`. It is static text, ticking only with the existing 1 s clock.
- **The composer.** It exists only on this tab. Ideas & Plan has its own Add field.

### 3.7 Competition › More

```
 Progress   Ideas & Plan   Live   More
 ┌────────────────┬──────────────────────────────────────────────────────────────┐
 │ Jobs & quota   │  (section body in the 760 px page column)                     │
 │ Audits         │                                                              │
 │ CV & package   │  Records: Digest · Event log · Facts · Git · Sources          │
 │ Records        │                                                              │
 │ Settings       │  (Settings = competition settings editor + notes)            │
 │ ────────────── │                                                              │
 │ Inspect prompt │  → opens the drawer                                          │
 │ Open on Kaggle │                                                              │
 └────────────────┴──────────────────────────────────────────────────────────────┘
```

### 3.8 Activity sheet (from the footer meters)

```
┌ Activity ──────────────────────────────────────────── ✕ ┐  slides in over main, 520 px,
│ Claude   5h 76% (cap 90%) · 7d 61% (curve allows 58%)    │  anchored at the sidebar edge
│          New work waits: above the 7-day curve           │
│ Kaggle   GPU 7.5 / 30 h this week · on pace              │
│          GPU ledger ⌄                                    │
│ In force default · 4 CPU · 8 GB · override until 18:00 [End now]
│          Throttled: you're busy (adaptive)               │
│ Workers  titanic · experimenter  ▬▬▭ 2.1 CPU · 3.2 GB    │
│ Occupancy (2 h) — Claude slots / Kaggle / Colab lanes    │
│ Operations  Service checks ⟳ 12s            [Cancel]     │
│ Tokens by role  [titanic ⌄]  …                           │
│                       Limits and schedules: Settings › Compute ›
└──────────────────────────────────────────────────────────┘
```

The 2 s polling of occupancy and limits status runs **only while the sheet is open**. Today it runs while the Compute route or pane is open.

### 3.9 Settings › Compute

This is a new page in `settings::PAGES`, rendered through `settings_view::extra`. It holds the existing `compute_view` sections unchanged:
- Default profile;
- Time windows (grid + editor);
- Temporary override;
- Battery;
- Concurrency;
- Colab;
- Claude usage pacing.

The read-only callout stays.

### 3.10 Narrow windows

- **Below 1100 px.** The sidebar overlays, as today. The drawer and the sheet cover the main area.
- **Below 900 px, or at 150 %+ zoom when the tab row would clip.** The tab labels shorten to Progress / Ideas / Live / More, and the header stats line moves under the tabs (as `comp::header` already does when narrow).

---

## 4. State and route changes in hk-app

### 4.1 New and changed types (`app.rs` unless noted)

```rust
pub enum Route { Overview, NeedsYou, Comp(String), Settings, Kickoff, Setup }   // −Inbox −Ideas −Compute
// key(): "overview" | "needs" | "comp:<slug>" | "settings" | "kickoff" | "setup"

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompTab { #[default] Progress, Ideas, Live, More }
pub enum ProgressMode { #[default] Ledger, Tree, Objective }
pub enum MoreSection { #[default] Jobs, Audits, Cv, Records(RecTab), Settings }
pub enum RecTab { #[default] Digest, Events, Facts, Git, Sources }          // was data::Tab (minus Audits/Cv/Settings)
pub enum Drawer { Exp { slug: String, exp: String, tab: DetailTab }, Prompt { slug: String, role: String } }
pub enum Sheet { Activity }

/// An addressable place: --open, the palette, e2e `nav`, layout.route.
/// "comp:titanic/progress/tree", "comp:titanic/more/records/events", "needs", "settings/compute".
pub struct Place { pub route: Route, pub tab: Option<CompTab>, pub sub: Option<String> }
```

- **`Route::Comp` keeps its single field.** The tab stays out of `Route`, so the 49 `Route::Comp(` call sites barely change and Back/Forward stays per screen. The tab lives in `CompUi.tab` (`screens/mod.rs`) and persists per competition.
- **`App`:**
  - remove `right_pane()`, `set_pane`, `Pane`;
  - add `drawer: Option<Drawer>`, `sheet: Option<Sheet>` and `fn open(&mut self, p: Place)`;
  - add `fn visible(&self) -> Visible`, a struct of route, slug, tab, mode, section, drawer and sheet. This becomes the **single source** that `data::r_show`, `screens::wanted` (`mod.rs` ≈340–390), `screens::tick_every`, the occupancy/limits polling (`data.rs:1858`, `compute_view.rs:123`) and `App::next_region` consult. Today each of them looks at `route` and `right_pane()` separately, which is the main regression risk.
- **`RState` (`data.rs`):**
  - `detail` + `detail_tab` + `drawer` → `App::drawer`;
  - `tab: Tab` → `CompUi.more`;
  - add `progress: ProgressMode` per competition (in `CompUi`, persisted).
- **`IdeasUi` (`screens/mod.rs`):**
  - drop `slug` (the screen is per-competition now) and `tab: ITab`;
  - add `status: BTreeSet<IdeaStatus>` (default Queued+Running), `query: String`, `research: bool`, `open_row: Option<String>`;
  - `r_tab` stays for the Research sub-view.
- **`ideas_model`:** `board()` → `list(ideas, tombstones, &filter) -> Vec<Row>` and `counts()`.
- **`Layout` (`layout.rs`):**
  - drop `right_pane`, `right_width`, `right_expanded`; old files still parse, because serde ignores unknown fields and the struct has no `deny_unknown_fields`;
  - add `drawer_width: f32` (clamped 360–1000);
  - `CompView`: add `tab`, `progress`, `more`. Keep `pane: Option<String>` as **read-only** (`#[serde(default, skip_serializing)]`) and map it once on load:
    - `ledger`, `map`, `objective` → Progress with that mode;
    - `ideas`, `plan` → Ideas;
    - `jobs`, `records` → More;
    - `gates`, `compute` → none;
  - `route` legacy keys: `inbox` → `needs`; `ideas`/`compute` → `overview`.
- **`Msg`:**
  - remove `TogglePane(Pane)`, `PaneExpand`, `PaneClose`;
  - add `Open(Place)`, `Tab(CompTab)`, `Progress(ProgressMode)`, `More(MoreSection)`, `Drawer(Option<Drawer>)`, `DrawerExpand`, `Sheet(Option<Sheet>)`;
  - `Drag::Right` → `Drag::Drawer`;
  - `CMsg::OpenPane` → `Msg::Progress(Objective)`;
  - `RMsg::{Tab, Drawer, OpenExp}` → the new `Msg`s;
  - `IMsg::{Comp, Tab}` → `IMsg::{Status, Query, Research, Expand}`.
- **`Menu`:** unchanged.
- **`motion.rs`:** `Key::Pane` / `closing_pane` → `Key::Drawer`, `Key::Sheet` / `closing: Option<Layer>`.
- **`Args` (`main.rs`):**
  - `--open` takes a `Place`;
  - `--pane` maps old names to a `Place` for one release (so the old screenshot lists keep working), then goes;
  - `--tab` stays for Settings pages and Ideas sub-views;
  - new `--show` values: `drawer:exp:e0006[:diff]`, `sheet:activity`.
- **`e2e.rs`:**
  - `pane X` → `tab X` / `more X` / `drawer …` / `sheet …`;
  - the state dump replaces `pane`/`tab` with `tab`, `mode`, `more`, `drawer`, `sheet`;
  - `press settings.open <slug>` opens More › Settings.
- **`hk-ui`:** no change needed. The drawer and the sheet use `hk_ui::motion::slide` with the existing `Edge::Right` / `Edge::Left`. A tab-bar helper, if any, goes in `hk-app/src/ui/mod.rs` next to `segmented`.

### 4.2 New view functions

| Function | Built from |
|---|---|
| `ui::shell::sidebar` (restructured), `footer` | `account_row` + the adaptive line + the ⚙ gear |
| `screens::comp::view` | a tab bar + `decision_strip` (from `gates_dock` / `gate_box`) + match on tab |
| `screens::comp::live` | today's `comp::view` body |
| `ui::progress::view` | `ledger_view::ledger_pane` (full width, no detail branch), `tree_view::pane`, `objective_view::pane` |
| `ui::drawer::view` | `ledger_view::detail` + a Transcript tab; `records::drawer` (prompt) |
| `screens::ideas::view(slug)` | `plan::pane` (top), `directions`, the new list, `research` |
| `ui::more::view` | `jobs` (from `jobs_pane`, competition part), `records::{audits, cv_package, settings_tab, digest, events, facts, git, sources}` |
| `ui::activity::sheet` | `compute_view::{meters, adaptive_rows, tokens}`, `occupancy_view::section_body`, the quota part of `jobs_pane` + `gpu_ledger`, `overlays::op_rows` |
| `settings_view::extra("Compute")` | `compute_view::{limit_inputs, grid, window_editor, override, battery, concurrency, colab, usage}` |
| `screens::needs::view` | `inbox::view` + kickoffs waiting + the overage callout + a competition filter |
| `ui::overview::view` | + `decision_strip(all)`, a slimmer `card` |

---

## 5. Keyboard and palette

Every existing action id is **kept**, so users' `keymap.toml` files stay valid; some are relabelled and retargeted. `defaults_have_no_conflicts` must still pass.

| Action id | Default keys | Target after | Label after |
|---|---|---|---|
| `palette.open` | Ctrl+K | unchanged | |
| `goto.experiment` | Ctrl+G | palette (experiments); a pick opens the drawer over the current tab | |
| `nav.back` / `nav.forward` | Alt+← / Alt+→ | unchanged | |
| `nav.overview` | g o | Overview | |
| `nav.inbox` | Ctrl+I, g i, **+ g n** | Needs you | "Needs you" |
| `nav.ideas` | g d | current (or last) competition › Ideas & Plan | "Ideas & Plan" |
| `nav.compute` | g c | toggle the Activity sheet | "Activity" |
| `nav.settings` | Ctrl+,  g s | Settings | |
| `nav.ledger` | Ctrl+L | competition › Progress › Ledger | "Progress" |
| `records.open` | — | competition › More › Records | "Records" |
| **new** `comp.tab.live` | g l | competition › Live | "Live" |
| **new** `comp.tab.more` | g m | competition › More | "More" |
| **new** `progress.tree` | g t | competition › Progress › Tree | "Trajectories" |
| **new** `comp.tab.next` / `comp.tab.prev` | Ctrl+Tab / Ctrl+Shift+Tab | cycle the tabs | |
| **new** `settings.compute` | — | Settings › Compute | "Compute limits" |
| `pane.expand` | Ctrl+Shift+E | expand or restore the drawer | "Expand the drawer" |
| `pane.close` | Ctrl+W | close the drawer, else the sheet | "Close the drawer" |
| `comp.1..9` | Ctrl+1..9 | the competition on its remembered tab | |
| `comp.pause`, `pause.all`, `comp.move_*`, `comp.rename`, `list.*`, `sidebar.toggle`, `focus.region`, `zoom.*`, `transcript.*`, `undo`, `help.keys`, `ledger.export`, `inspect.prompt` | unchanged | `transcript.*` act on the Live tab, switching to it if needed; `ledger.export` opens Progress; `inspect.prompt` opens the drawer | |

**F6 regions:** sidebar → main → drawer or sheet (when open) → composer (Live only).

**The palette.** Every place reachable by clicking must also be reachable by typing, and a test enforces it (§8):
- **Screen items:** Overview, Needs you, Settings, Settings › Compute, Activity, Setup wizard, New competition.
- **Per competition:** its `comp:` item.
- **Tab actions** for the current (or last) competition: Progress, Trajectories, Objective (exact only), Ideas & Plan, Research, Live, More › Jobs / Audits / CV & package / Records / Settings, Inspect prompt. Generating them only for the current competition keeps the list short.
- **Pick routing:** `exp:` picks open the drawer; `idea:` picks open Ideas & Plan with that row expanded and the status chips widened to include it.

---

## 6. What gets deleted

- `shell::mode_switch`, the pane icon row, the right-pane host `shell::right_pane`, `handle(Drag::Right)` and the `PANE_MIN` / `MAIN_MIN` logic in `main_width`.
- `enum Pane` with `ALL`/`key`/`label`/`icon`/`parse`; `App::right_pane`, `set_pane`, `data::{ensure_pane, update_pane}`; `ui/screens.rs::pane_body`; `Msg::{TogglePane, PaneExpand, PaneClose}`.
- `Route::{Inbox, Ideas, Compute}` and their nav rows. Legacy keys are kept only in `Route::parse`.
- `screens::ideas::view`'s competition chooser, the kanban `board(…, stacked)`, `ITab`, `ideas_model::board` and `COLUMNS`.
- `screens::inbox::pane` (the gates pane) and `comp::gates_dock`, which the decision strip replaces. `gate_box` and `gate_card` stay.
- `compute_view::pane` and `compute_view::view` as a route. Its sections move; `research_payoff` is dropped as a duplicate of `ideas::r_payoff`.
- `ledger_view::jobs_pane` as a pane: split between More › Jobs and the Activity sheet.
- `records::pane`'s 8-tab segmented row; `data::Tab::{Audits, Cv, Settings}` are lifted to `MoreSection`.
- Layout fields `right_pane`, `right_width`, `right_expanded`; `CompView.pane` once the migration has run for a release.
- Overview card stats "Gates" and "Experiments". The count stays in the card's tooltip and in the competition header.
- Screenshot list rows that set `right_pane`. They are rewritten (§8), not lost.

---

## 7. Migration steps (each compiles and passes its tests)

Locally: only `cargo check -p hk-app` and targeted bursts (`cargo test -p hk-app <module>`). Full suites, release builds, screenshots and benches run on Colab, per the house rules. No live runs and no service start.

| # | Step | Compiles because | Tests and shots |
|---|---|---|---|
| 0 | **U0** (§0): `Due` + `due_line` in `gates_model`; `inbox`, `comp::gate_box` and `slackfmt` use them | Additive | New `gates_model` and `slackfmt` tests; re-shoot 56/91 (inbox) |
| 1 | **`Place` + `Visible`**: add `Place` parse/key (legacy keys too); add `App::visible()`, computed from today's route + pane; route `r_show`, `screens::wanted`, `tick_every` and the polling through it. No UI change. | Pure refactor; `Pane` still exists | Round trip `Place` ↔ key incl. legacy; existing `screens/tests.rs` wanted-key tests unchanged |
| 2 | **Competition tabs**: `CompTab` in `CompUi` + `CompView.tab`; `comp::view` gets a tab bar. Live = today's body; Progress = `ledger_pane` full width; Ideas & Plan = `ideas::pane` + `plan::pane` stacked (old visuals for now); More = `records::pane` + the jobs list. The pane icons still work alongside. | New arms only | `--open comp:titanic/<tab>` shots ×4 dark/light |
| 3 | **Drawer**: `Drawer` / `Msg::Drawer`; `open_exp` and transcript links open the drawer over the current tab (no `Pane::Ledger`); add the Transcript tab; move `records::drawer` into `Drawer::Prompt`; Progress modes Tree/Objective. The Map/Objective/Ledger panes now just open the tab. | `Pane` variants still parse | Drawer shots (summary, diff, transcript, expanded); tree/objective modes; bench `scroll` with `--open comp:titanic/progress` |
| 4 | **Ideas & Plan rewrite**: `ideas_model::list` + chips + Dead ends; Plan section; Directions section; Research sub-view. Delete the kanban, `ITab`, `Route::Ideas` (legacy key → Overview) and the Ideas/Plan panes (their icons open the tab). | `nav.ideas` retargeted in the same commit | `ideas_model` list/count tests replace `board_columns`; shots 102/103/67 equivalents |
| 5 | **More**: `MoreSection`/`RecTab`; More's section nav; `CsOpen` → More › Settings; delete `records::pane` tabs and the Jobs/Records panes. | e2e `settings.open` updated in the same commit | e2e `smoke.hks` and `live/p*.hks` updated; More shots ×5 |
| 6 | **Needs you + Overview strip + decision strip**: `Route::Inbox` → `NeedsYou` (legacy key kept); kickoffs + overage on Needs you; `decision_strip` on Overview and the competition; delete the Gates pane and `gates_dock`. | | Needs-you key tests (J/K/A/R) moved; Overview with and without the strip |
| 7 | **Activity sheet + Settings › Compute**: the `Sheet` type; split `compute_view`; polling keyed to `Sheet::Activity`; delete `Route::Compute` and the Compute pane; footer meters open the sheet. | `nav.compute` retargeted | Bench `idle` (overview + comp, sheet closed and open); occupancy shots 157/158 via `--show sheet:activity`; settings page shot |
| 8 | **Shell cleanup**: delete `Pane`, the right-pane host, `mode_switch`, the pane icons, `Drag::Right` and the Layout `right_*` fields; restructure the sidebar (Needs you first, footer gear); final keymap and palette and the cheat-sheet groups; drop the `--pane` alias. | The compiler finds every leftover `Pane` use | All §8 checks; full suite on Colab |
| 9 | **Docs and suite**: new `shots-ia.list`; retire the `right_pane` rows in `shots-restyle.list` / `shots-tree.list` / `shots-occupancy.list` / `shots-results.sh`; update `app-design.md` §2 and the `app-plan.md` UX notes; close review row UI with the target count. | Docs only | Screenshot review against §3 |

Steps 2–7 can each be one commit. Each leaves the old path working until step 8 removes it. This avoids a big-bang change to `app.rs` (2.3k lines).

---

## 8. Verification

**Unit tests (hk-app):**
- `Place` parse/key round trip, including the legacy `inbox`, `ideas`, `compute`, `comp:x` keys and the `/tab/sub` forms.
- Layout migration: a layout.json from today (`right_pane:"ledger"`, `comps.titanic.pane:"map"`) loads as Progress/Tree, and serialising it drops `pane`.
- Keymap: `defaults_have_no_conflicts`; every id in the old `ACTIONS` still resolves; a user file binding `nav.compute` loads without problems.
- **Reachability**: for every `Place` in `Place::ALL_FOR(slug)` there is a palette item or action leading to it.
- **Data wiring**: for every `Visible` variant, `wanted()` / `r_show()` request the keys that view renders. This extends the existing `screens/tests.rs` tests. It is the guard against blank sections after the move.
- `ideas_model::list` / `counts`; `gates_model::due_line` (U0).

**e2e hook** (`crates/hk-app/scripts/e2e/`): `smoke.sh` with the updated `smoke.hks` / `errors.hks`, plus the `live/*.hks` scripts. Their `nav inbox`, `tab audits` and `settings.open` steps get rewritten.

**Screenshots** (`scripts/shots-noinput.sh` with a new `shots-ia.list`; Colab with Xvfb and lavapipe):
- dark and light for every §3 wireframe;
- the drawer and the sheet;
- 1100 px and 150 % zoom variants;
- the mock (read-only) and an archived competition;
- `comp:quantum` (exact objective) for the Objective mode;
- `TREE_FX=1` forest for the Tree mode.

**Benches** (`scripts/shots-results.sh` driving `src/bench.rs`), against the same budgets as [app-plan.md](app-plan.md):
- `startup` (`--open comp:titanic`);
- `idle` (Overview, and a competition with the sheet closed: 0 frames, < 10 ms CPU/min);
- `scroll` (10k-row ledger on Progress);
- `tscroll` (Live).

The brief mentioned "e2e/bench". No such directory exists: the benches are `bench.rs` + `shots-results.sh`, and the e2e scripts are in `crates/hk-app/scripts/e2e/`.

**Target count for the review row:** the number of persistently visible click targets in the chrome, meaning the title bar plus the sidebar nav, not counting competition rows.
- Today: ≈ 26 (title bar ≈ 20, nav 6).
- Target: ≤ 14 (title bar 9, nav 3 + gear + meters).
- Count it from the before/after Overview shots and record it in the row.

---

## 9. Risks

1. **The side-by-side view is lost.** Today a user can keep the ledger pane open beside the live transcript. Mitigations:
   - the drawer opens over Live from any result card or link;
   - the Live header keeps "Recent results" in the view menu.

   See Q2.
2. **Blank sections after the move.** Reads are keyed on route and pane in three places today. `Visible` (step 1) plus the data-wiring test is the guard.
3. **Polling and idle CPU.** The 2 s occupancy and limits polling must follow the sheet. If it doesn't, it either never polls (stale data) or polls forever (breaking the idle budget). The idle bench runs with the sheet open and closed.
4. **Persisted state.** Old `layout.json` and `keymap.toml` files must load cleanly. Covered by the legacy parse, keeping every action id, and the migration tests.
5. **Screenshot churn.** About 30 list rows use `right_pane` / `--pane` / `--tab`. The `--pane` alias keeps them running until step 9, so each step's shots stay comparable.
6. **Losing the kanban's overview.** The status chips with counts carry the same numbers. Default chips: Queued + Running.
7. **Ctrl+Tab** may be consumed by iced focus traversal. The g-chords cover it, and the binding is tested in e2e.
8. **Merge contention.** Wave-1 U0 touches `inbox.rs` / `comp.rs`, so it lands first. The rest of wave 1 is in `harnessd`, so there is little overlap.
9. **Special competition states must still render.** These are archived (read-only banners on every tab), in kickoff (no tabs, as today), exact-objective (the Objective mode) and mock/disconnected (`service_empty` per tab).

---

## 10. Open questions for the owner

Answered on 5 Dec (§R.1): Progress first then the last tab; a slim toggleable Recent results rail on Live; research as a sub-view of Ideas & Plan.
