# Desktop app design (M2)

The harness app is modelled on the Claude Code desktop app's look and feel. This file records what that app's UI looks like, measured from a screenshot of the running app on this laptop (dark theme, 1887×1068 window, 2026-11-28), and maps each part to the harness. No app code or files were read: only the rendered window, plus the app's documented, user-visible features. "Observed" means seen and measured in the screenshot. "Documented" means the feature exists in the app but wasn't visible in that screenshot.

## 1. Reference: the Claude Code desktop app

### Layout

```
┌──────────────┬──────────────────────────────────────────────┬────────────────────┐
│ ≡ ▢ ‹ ›  [💬|</>] │ Title ▾                  ☰ >_ ± 🌐 📁 ⋯  Share  ○ ○ ○ │  (title bar, ~60 px)
├──────────────┼──────────────────────────────────────────────┼────────────────────┤
│ Nav items    │ ≡ (chapters)                                  │ ‹ Pane title  ■ ⤢ ✕ │
│              │   assistant text, unboxed                     │ condensed live      │
│ Pinned ▾     │                     ┌───── user bubble ─────┐ │ transcript of a     │
│  ● item      │                     └───────────────────────┘ │ subagent / pane     │
│ Group ▾      │   Ran 3 commands, … ›   (muted, one line)     │ content             │
│  item  ⋯     │   ┌ task list card ───────────────────────┐   │ +161 (green)        │
│ Group ▾      │   │ ◌ step  ○ step  ○ step                │   │                     │
│              │   └───────────────────────────────────────┘   │                     │
│              │   ⁘ Doing something…  1m 1s ›  (live line)    │                     │
│              │  ┌ composer ─────────────────────────────┐    │                     │
│ (account)  ▾ │  │ +  text…                       ↵  🎙  │    │                     │
│              │  └───────────────────────────────────────┘    │                     │
│              │        Model  Effort   Permission mode  ◌     │                     │
└──────────────┴──────────────────────────────────────────────┴────────────────────┘
```

| Region | What it is (observed unless marked) |
|---|---|
| Title bar | About 60 px tall. A custom, frameless bar that holds controls. Left: menu, sidebar toggle, back/forward, and a two-way mode switch (chat / code) drawn as a segmented control. Centre-left: the session title with a dropdown chevron. Right: icon buttons that toggle side panes (tasks, terminal, diff, browser, files), an overflow menu, a Share button, and the window controls as small round buttons. |
| Sidebar | About 380 px wide, one shade lighter than the main area. Top: navigation items with outline icons. Then a collapsible "Pinned" section, with a coloured icon per item, and collapsible groups per project or folder, one line per item. The selected item is a filled, rounded row with a `⋯` menu. Bottom: an account row. |
| Transcript | One centred column, with text about 890 px wide inside a ~1000 px main area. Assistant text has no box. User messages are right-aligned in a rounded bubble one shade lighter than the background. Tool work is collapsed into one muted line ("Ran 2 commands, started watching ›") that expands on click. A task-list card (rounded, hairline border) shows spinner, done and dashed-circle states. A live activity line shows animated accent-coloured dots, a description and an elapsed timer ("1m 1s ›"). A chapter/table-of-contents icon sits at the column's top left. |
| Composer | Docked at the bottom of the column, as wide as the column. A filled box with rounded corners (~16 px): `+` on the left, send and mic on the right. Under it are small inline pickers (model + effort, permission mode) and a status spinner. |
| Right pane | About 500 px wide, opened from the title-bar icons. Example seen: a subagent's live transcript with back, stop, expand-to-full and close buttons. Its condensed lines carry green `+N` change counts. |
| Documented, not in the screenshot | Split view (two sessions side by side); a floating chapter table of contents with dividers in the transcript; a next-step box at the end of a turn (two- or three-sentence recap, one question, one or two buttons); panes for diff, terminal, tasks, plan, browser and artifacts; session status in the sidebar; light, dark and system themes. |

### Visual tokens (dark theme, sampled from pixels)

| Token | Value |
|---|---|
| Main background (transcript, title bar, right pane) | `#191919` |
| Sidebar background | `#1f1f1f` |
| Selected sidebar row | `#404040` |
| User bubble | `#252525` |
| Composer fill | `#303030` (no separate border) |
| Hairline dividers | `#302f30`; card border about `#222222` |
| Primary text | `#efefef` |
| Secondary / muted text (tool summaries, group labels) | `#9c9c9c`–`#9e9e9e` |
| Link / slash-command highlight | `#6f9ef5` |
| Accent (live activity dots) | `#e17051` (terracotta), used sparingly |
| Additions | `#00ec3f` |
| Body text | about 17–18 px glyphs on a 28 px line pitch (≈ 1.6 line height) |
| Sidebar rows | about 45 px pitch |
| Corners | about 12 px (bubbles, cards, selected rows) to 16 px (composer) |
| Icons | outline style, one weight |
| Depth | flat: shades of grey and hairlines, no heavy shadows |

### Interaction patterns

- **One line per piece of work.** Anything long-running shows as a single live line with an elapsed timer, and details open on demand. The transcript stays readable however much work happens underneath.
- **Progress lives in one card.** A task list under the latest message shows the plan and its state.
- **Panes on demand.** Side panes open from title-bar icons, stack on the right, resize, and expand to full width. Nothing is open unless asked for.
- **Decisions are buttons.** A turn that needs the user ends with a short recap, one question and one or two buttons.
- **Settings in context.** The model, effort and permission mode sit as pickers under the composer, not buried in a settings page.
- **Quiet chrome.** Grey shades, one accent colour, generous spacing, large readable text.

## 2. The harness app, mapped

| Claude Code desktop | Harness app |
|---|---|
| Sessions grouped by folder, plus Pinned | Competitions grouped (active, finished, hackathons), plus Pinned. Each row has a status dot (running / waiting on a gate / paused / limit-paused), the champion score and the gap to the frontier, and a badge for open gates. |
| Nav items | Needs you (decisions, alerts, kickoffs; badge) and Overview. Settings is a gear in the footer; live usage is the Activity sheet behind the footer meters (docs/ui-ia-plan.md). |
| Mode switch | None: the sidebar's Overview row and competition rows do this (removed in the IA overhaul). |
| Title with dropdown | Competition name and phase. The dropdown has pause/resume, open the workspace, open on Kaggle, and open the git repo. |
| Title-bar pane icons | None. A competition has tabs instead: Progress (ledger and chart, trajectories, objective), Ideas & Plan, Live, More (jobs, records, settings); experiment detail opens in a drawer over any screen. |
| Transcript | The live worker transcript: strategist, experimenter and auditor turns. Tool calls collapse to one muted line. Each experiment ends in a result card: holdout score, gain, CI, P(better), spot check, audit verdict. Phase changes are chapter dividers. |
| Task-list card | The current step cycle: worker → lint → smoke → full → score → audit, with live states. |
| Live activity line + timer | What is running right now, e.g. "smoke kernel on Kaggle · 2m 14s ›" or "strategist reading discussions · 48s ›". |
| Right-pane subagent view | A worker's own transcript, with stop and expand. |
| Composer + pickers | Composer for an idea or a message to the strategist. Pickers under it: role models/effort, the limits profile, run/pause. |
| Next-step box | Gate cards: recap, then Approve / Reject (LB probe, plan diff with its veto countdown, final picks). |
| Split view | Two competitions side by side. |
| Account row | Claude usage meters (five-hour and seven-day utilisation) and Kaggle GPU quota. |

## 3. Requirements this adds to architecture §14

- Ship the dark tokens above as the default theme, plus a light theme. The light tokens weren't sampled, because the app was in dark mode and its settings weren't changed.
- Use the same type scale and density by default: about 17–18 px body text, 1.6 line height, 45 px sidebar rows. "Compact" and "comfortable" density presets cover users who want other spacing.
- One accent colour, user-configurable, used only for live activity and focus.
- Every component listed in section 2 is in M2 scope. Nothing else is.
- The M2 toolkit spike (GPUI vs iced) renders this exact layout with these tokens, so the comparison is like for like.
