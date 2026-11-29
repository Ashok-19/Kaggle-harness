# App restyle and polish pass

This spec closes the gap with the Claude Code desktop look. It comes from an Opus review of all 34 screenshots plus web research (2026-11-29), after the user said "the colour scheme and design language are a little off" and asked for "the little refinements everywhere".

## What the research confirmed

**Fonts.** Claude uses its own fonts: anthropicSans for the UI, anthropicSerif for replies on claude.ai, and anthropicMono for code (ligatures off). They aren't publicly licensed. The usual open substitute is **Inter**. The Code tab is sans everywhere except code.

**Icons.** Anthropic uses a custom variable outline icon font. The closest open set is **Lucide** (ISC licence) at about a 1.5 px stroke.

**Colours.** The brand clay is `#D97757` (dark variant `#C6613F`). The neutrals are nearly grey, and borders are near-white or near-black at low opacity.

**Code tab layout (April 2026 redesign).**
- Tool activity is collapsed in Normal view, with a Verbose mode.
- There is a `+` in the composer, with pickers under it and a usage ring.
- The Changes card shows `+12 -1`.

## Design tokens

### Colours

| Role | Dark | Light | Notes |
|---|---|---|---|
| bg.main | #191919 | #FFFFFF | |
| bg.sidebar | #1F1F1F | #F7F7F6 | |
| bg.hover | #2A2A2A | #F0F0EE | |
| bg.selected | #404040 | #E8E8E6 | |
| bg.raised (bubble, inline code) | #252525 | #F2F2F1 | |
| bg.field (composer, inputs, no border) | #303030 | #F0F0EE | |
| bg.popover | #262626, 1 px #3A3A3A, shadow 0/8/24 @35% | #FFFFFF, #E2E2DE, shadow @12% | The only elevation. |
| line.hairline | #302F30 | #E6E6E3 | |
| line.strong | #4A4A4A | #D4D4D0 | |
| text.primary | #EFEFEF | #1A1A19 | |
| text.secondary | #C3C3C3 | #3D3D3A | |
| text.muted | #9C9C9C | #6B6B67 | |
| text.faint | #737373 | #8F8F8A | Placeholders and disabled only. |
| link / info | #6F9EF5 | #2563C9 | Also the "needs you" dot. |
| **accent** | #E17051 | #C25A3A | **Only** for live activity, a running status, the send button when it can send, the keyboard focus ring and the current find match. |
| success | #6FBF86 | #2E7D4F | Text and icons only. |
| warning | #D6A645 | #8A5D00 | Text and icons, plus callout borders at 40%. |
| error | #E36A5F | #C2362B | Text and icons, plus error badges. |
| diff add / del | #00EC3F, line tint 10% / #E36A5F 10% | #1A7F37 / #C2362B | |
| selection | link at 30% | link at 25% | |
| focus ring | 2 px accent at 70%, 2 px offset | same | Keyboard focus only. |

**Chart palette.** Muted Okabe-Ito with no orange-red: blue #6F9EF5, teal #4FB39A, amber #D6A645, violet #A98EE0, pink #D77FA8, sky #63B8D9. Fills use 45% alpha. Every series also gets a marker shape.

### Typography

**Fonts.** Inter 4.x (OFL), bundled at 400, 500 and 600. For aligned numbers, "Inter Tab": a renamed copy of Inter with `tnum` frozen in by `pyftfeatfreeze -f tnum -S -U Tab`. JetBrains Mono (OFL) is for code, diffs and raw prompts only, with ligatures off. Default user fonts still override.

| Role | Size / line | Weight |
|---|---|---|
| Page title | 22/28 | 600 |
| Section / card / pane title | 16/22 | 600 |
| Transcript body (15–18) | 16/28 | 400 |
| UI text (rows, inputs, menus) | 14/20 | 400; buttons 500 |
| Metadata | 13/18 | 400, muted |
| Label / column header | 12/16 | 500, muted, sentence case, never ALL CAPS |
| Big metric | 20/24 | 600, tabular |
| Code | 13/20, inline 0.9 em | 400, on raised |

### Spacing, sizes and radii

**Spacing.** A 4 px grid: 2, 4, 8, 12, 16, 24, 32, 48.

**Heights and widths.**
- Controls 28 px, icon buttons 32, nav rows 36, competition rows 44, title bar 52.
- Page column capped at 760 px; the transcript keeps 890; gutters 24.

**Radii.**

| Radius | Used for |
|---|---|
| 4 | kbd, inline code |
| 6 | small buttons |
| 8 | buttons, inputs, rows |
| 12 | cards, bubbles, popovers |
| 16 | composer |
| full | toggles, send button |

**Elevation.** Everything is flat, except popovers, menus, the palette and toasts, which share the one shadow.

### Icons

Lucide, subset from `lucide-static`'s `lucide.ttf` with `pyftsubset` to about 50 glyphs. It's loaded as a font and wrapped in `icons.rs` (`enum Icon → char`).
- 16 px in 32 px targets; 20 px in the composer.
- Muted by default; primary when on or hovered.
- Never mixed with Unicode symbols.

**Mapping.**

| Current | Lucide |
|---|---|
| ☰ palette | command |
| ◧ | panel-left |
| ‹ › | chevron-left / chevron-right |
| ☷ ledger | table-2 |
| ✧ ideas | lightbulb |
| ⚑ plan | map (chart marker: flag) |
| ⚙ jobs | cloud-cog |
| ⚙ settings | settings |
| ◆ gates / ✉ inbox | inbox |
| ▤ compute | cpu |
| ◎ objective | target |
| ≣ records | scroll-text |
| ⌂ overview | layout-dashboard |
| + | plus |
| ⋯ | ellipsis |
| ▸ ▾ ▼ ▴ | chevron-right / chevron-down / chevron-up, 12 px |
| ▲ ▼ in Δ | none: a signed number instead |
| ‖ ⏸ | circle-pause / circle-play |
| window – ▢ ✕ | minus / square (copy when maximised) / x |
| ⤢ ⤡ | maximize-2 / minimize-2 |
| ↻ | refresh-cw |
| ⌕ | search |
| ⧉ | copy |
| ↵ send | arrow-up |
| ☾ | bell-off |
| ★ champion | crown, muted |
| ◉ ○ | circle-dot / circle |
| ☐ ☑ | square / square-check |
| ● running | animated loader-circle in accent |
| ◆ gate | 6 px info-blue dot |
| ◐ | hourglass |
| ◌ | circle-dashed |
| ✓ | check, muted |
| ! | triangle-alert |
| ■◆ fact/inferred tags | the words "Fact" / "Inferred" |
| ◇ family | git-branch |
| column reorder ← → | grip-vertical |
| ◇ phase marker | milestone |

## Component rules

**Title bar**
- The mode switch is a segmented control, 28 high, radius 8, with track = sidebar colour.
- The title reads "titanic · Explore" with a chevron. No diamond, no monospace pill.
- The pane icons form one group. Pause all is an icon button with its label.
- The close button hover is an error fill.

**Sidebar**
- Competition rows are one line, 44 px high: status icon, name, and the score right-aligned in muted tabular figures. Experiment count and id go in the tooltip.
- Count badges are muted numbers with no fill. A red fill is used only for errors.
- "◆ you" becomes the blue "needs you" dot.
- Usage meters are neutral bars that turn warning at 80% and error at 95%.

**Competition header.** One muted metadata line inside the column, e.g. "Champion 0.8436 (e0004) · LB 0.8014 · 6 experiments · resumed 3h 54m ago".

**Task-stage card**
- Hairline border, radius 12, no fill.
- Done stages show a muted `check`, the running stage a spinner in accent, pending stages `circle-dashed` in faint, separated by gaps with no arrows. "Detail ›" sits at the right.
- The live line moves out of the card.

**Activity line.** It sits under the latest item: accent dots, primary text, muted timer, `›`. It appears only while work is running.

**Tool lines**
- Consecutive calls are grouped into one muted line, e.g. "Read 1 file, ran 2 commands ›". One line, ending in an ellipsis if it overflows.
- Expanding shows the arguments in a code block.
- Dividers are hairlines with a centred muted label.

**Result cards**
- Run summary: "Run finished · 4 turns · $0.09 · 21s", with no box.
- Experiment: "e0006 · Not accepted · holdout 0.8436 · ±0 vs champion · P(better) 0.50 ›". Expanding it shows an indented grid with no box.
- Only "New champion" is in success colour.

**Gate boxes (Claude's next-step box)**
- Hairline border, radius 12, above the composer.
- A recap of 2–3 sentences, one question, then a neutral primary button (inverted: text-colour fill) and a ghost secondary.
- The countdown reads "Applies in 3h 11m" with a `clock` icon. Then "+5 more in Inbox ›".

**Filters.** Chip rows become a Filter menu button. Active filters appear as removable tokens. Mutually exclusive options use one segmented control.

**Composer**
- Column width, field fill, radius 16, no border.
- `plus` opens the slash-action menu, replacing "Actions ▾".
- Send is a 32 px round `arrow-up`, accent when it can send and faint otherwise.
- The pickers below are muted text with a chevron.

**Tables.** Sans with tabular figures, numbers right-aligned, no zebra stripes, hairline rules, hover and selected fills. Status is written as words. Δ is signed: positive in success colour, otherwise secondary.

**Charts.** Labels in 12 px muted sans, popover-style tooltips, hairline gridlines.

**Inbox.** Gate boxes in a 760 column, with a muted "Plan change · titanic · 13h ago". Keyboard hints go in tooltips.

**Settings.** One list per category with hairline dividers. A search hit gets a link tint at 15% that fades after 1.5 s.

**Palette.** A 640 px popover with group headings and a muted icon per kind. Shortcuts as kbd on the right. No orange ring.

**Wizard.** Sections separated by hairlines. Results as icons. A per-row `refresh-cw` plus one "Recheck all".

**Toasts.** Bottom-right, 360 px, popover style, at most 3. They auto-dismiss after 5 s, pausing on hover; errors stay until dismissed.

**Empty states.** A 24 px muted icon, one sentence, one action.

## Per-screen changes (by screenshot number)

**03, 14, 15, 19 — Competition**
- Align the header, task card, gates and composer to the column.
- Remove the Results chip row.
- Text/You/Tools/Cards and Expand tools become a Normal/Verbose view menu.
- "Next" becomes F8, plus a floating "Jump to latest" shown only when scrolled up.
- "Since you last looked" becomes a muted line.
- Hairline run dividers.
- Inline code: neutral text on raised.

**07, 16 — Inbox**
- The gate-box rules above.
- Consistent verbs: Approve/Reject in general; Apply now/Veto only for plan changes that would auto-apply.
- The selected card gets a strong line, not the accent.
- One read-only banner.

**02, 20 — Overview**
- A flat list or hairline cards in a 760 column.
- No amber on the gap, no red on gate counts.
- Muted phase timeline segments with labels that don't collide.
- Fix "1 gates waiting".

**01 — Wizard.** As above; toasts don't overlap content.

**05 — Palette.** As above.

**06 — Cheatsheet.** Sans keycaps with a 1 px border and radius 4. Use "or" instead of "·".

**08 — Settings.** List rows, no terracotta. "Open app.toml" becomes a link at the foot of the list.

**17, 18 — Ideas**
- The competition becomes a header dropdown.
- Source and priority become dropdowns.
- Card meta line: "i0010 · strategist · P1".
- Single-line muted family.
- Direction class as muted text; "Stale" in warning.

**21, 22, 34, 04 — Ledger**
- The table and chart rules.
- The columns popover gets Lucide checkboxes and a drag grip.
- Toolbar: a `columns-3` icon plus a ⋯ menu with Copy TSV and Export CSV.
- Range as a segmented control; log, LB and gap in a "Display ▾" menu.
- Drop the footer hint.

**23, 24 — Detail**
- Prose at 760.
- A 20 px tabular metric strip.
- Diff: tinted add and delete lines, muted hunk headers, the empty commits line hidden.

**25 — Jobs.** Tabular sans. Colour only running and failed rows.

**26–29 — Records**
- "Copy as markdown" becomes secondary.
- Event names in primary text, not orange.
- Filter as you type; no Search button.
- Audit pass in success colour with a check.
- The raw prompt stays monospace.

**30, 31 — Compute**
- Hairline sections instead of cards.
- Week grid: series colours at 45%, radius 3, 2 px gaps.
- Neutral bars.
- The mock note moves to the banner.

**32 — Objective.** Monospace for SHAs only. A muted crown. The non-commercial licence row in error colour with an icon.

**10–13 — Kickoff**
- Pending kickoffs in a list or dropdown, not overflowing tabs.
- Sentence-case labels.
- The not-joined warning becomes a callout.
- Stepper: check marks for done steps; the current step in semibold.
- Radio rows use `circle-dot`, with "Recommended" as muted text.
- The source column as muted words; only "You say" in warning.
- Monospace stays for field keys and values.

**09, 33 — Light theme.** Apply the light tokens. Fix the header wrap overlap in 33.

## Polish pass (refinements only)

**Grid and rhythm**
- Everything on the 4 px grid, with one left edge per column.
- Spacing: 8 inside a group, 16 between rows of controls, 24 between sections, 48 above a page title.

**States and cursors**
- Every control has hover, pressed, focus (ring, keyboard only) and disabled states.
- Disabled is 40% opacity, with a tooltip giving the reason. Links underline on hover.
- Cursors: pointer on clickable things, text cursor on selectable text, resize cursors on column edges and splitters, not-allowed on disabled controls.

**Motion.** At most 150 ms, ease-out, and only for pane open/close, chevron rotation and the settings-hit fade. There is no idle frame subscription, and reduce-motion turns all of it off.

**Loading.** After 300 ms with no data, show 3 static skeleton rows. A pending button shows a spinner and stays disabled.

**Empty and error states.** An icon, one sentence and one action. An error says what failed and the single fix.

**Wording**
- Sentence case. No internal ids as labels (`plan_diff` becomes "Plan change"). Correct plurals.
- One name per concept: Plan change, Holdout, Champion, experiments, Kaggle GPU.
- One icon per concept.

**Truncation.** One line with an ellipsis and a 500 ms tooltip. Paths and hashes truncate in the middle. Numbers are never truncated, and chips never wrap.

**Numbers and dates**
- Scores to 4 dp, with full precision in the tooltip.
- A real minus sign (U+2212) and an explicit "+".
- Durations show at most two units, e.g. "3h 11m".
- Dates: relative under 24 h, "Sat 14:57" within 7 days, "28 Nov 15:22" after that. Local time; UTC only in tooltips.

**Scrollbars.** 6 px wide with a 2 px margin and a transparent rail. The thumb is the strong line colour at 35%, rising to 70% on hover or drag.

**Selection.** One selection token everywhere.

**Focus order.** Title bar, sidebar, main, right pane, composer. F6 cycles between regions, Tab moves within one, and Esc closes the topmost overlay. Focus returns to the control that opened an overlay.

**Tooltips.** "Label · Ctrl+L" on every icon-only control. A tooltip never covers its own target.

**Resizing**
- Minimum window size is 960×600.
- Below 1100 px the sidebar becomes an overlay.
- The right pane is at least 360 px and the main area at least 480 px; otherwise the pane covers the main area.

**High-DPI.** Whole-pixel icon sizes and 1 px hairlines. Check at 100, 125, 150 and 200% zoom; zoom scales every token.

## Keep as-is

- The measured dark surfaces.
- The transcript widget: bubbles, markdown, id links, find.
- The sidebar and title-bar structure, the pane toggles, and tooltips that show shortcuts.
- The keyboard model, cheatsheet and palette.
- Virtual table performance and resizable columns.
- Chart marker shapes.
- The contrast tests, density presets, theme override files and the reduce-motion setting.
- The kanban layout.
- Monospace for diffs, code and prompts.

## Implementation notes (iced 0.14)

**Tokens and helpers**
- Extend `Tokens` in `crates/hk-app/src/theme.rs`: hover, popover, line_strong, text2, info, warn, sel, focus, num_font, plus Space and Radius constants.
- Map them into `hk_ui::Style` via `transcript_style`.
- Retire `ui::chip` (49 call sites) in favour of a `meta()` text helper.
- Point `ui::num` at `num_font`.

**Fonts**
- Bundle the font files in `crates/hk-app/assets/fonts/`.
- Load them with `iced::application(..).font(include_bytes!(..))` and `.default_font(Font::with_name("Inter"))`.
- iced's `Font` carries no OpenType features, which is why the tabular figures come from the baked "Inter Tab" copy.
- hk-ui already enables `tnum` through cosmic-text for the transcript.

**Icons.** A subset of the Lucide TTF plus `icons.rs`. It needs no new crate and no svg feature.

**Motion.** Use `window::frames()` only while something is animating.
