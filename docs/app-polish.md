# App polish and customisation (v1 / v1.1)

These come from an Opus brainstorm with web research (2026-11-29). Its references were OpenCode-Rune (MIT), Zed, Linear, Raycast, Cursor and the Claude desktop apps. The rule is strict: anything that doesn't help monitor or steer the harness is rejected as bloat. Costs and the full source list are in the brainstorm output; this is the decided list.

## v1: ships with the first full app

**Appearance**
- Whole-app zoom: Ctrl+= / Ctrl+- / Ctrl+0, from 80% to 200%.
- Separate UI and code fonts and sizes. Scores and timers use fixed-width digits so they don't jitter.
- Scores at the metric's precision, with ▲/▼ and the change against the champion.
- A chart palette that is safe for colour blindness, with a marker shape as well as a colour.

**Layout**
- Hide the sidebar with Ctrl+B. Expand a pane to full width.
- Transcript width: narrow, default or wide.

**Navigation**
- A Ctrl+K palette over competitions, actions, settings rows, experiment ids and ideas. Recent items rank first.
- Ctrl+G jumps to an experiment. Alt+← / Alt+→ go back and forward.
- Shortcuts are shown in tooltips and menus, and `?` opens a cheat sheet.
- J/K move through every list.
- The keymap lives in `keymap.toml`, with chords and conflict detection.

**Transcript**
- The view follows new output by default. When you scroll up, a "N new ↓" pill appears and the view never jumps.
- A "since you last looked" divider with a one-line summary, e.g. "3 runs · +0.0041 CV · 1 gate waiting".
- Find with Ctrl+F, with a match count and a whole-transcript index.
- F8 steps to the next experiment, gate or error.
- Collapse or expand all tool lines. Filter by role.
- Relative timestamps, with the absolute time on hover; a setting switches to absolute.
- Copy a message, a code block, an id or a sha. Experiment ids in text are links.

**Data**
- Ledger columns can be chosen, reordered and resized, and are saved per competition.
- Sort on any column, a quick filter, and preset filters: champions, failed, 24 h, audit-flagged, family.
- Copy a row as TSV, export the view as CSV, copy the digest as markdown.
- Chart options: range (24 h, 7 d, all), log axis, LB dots on or off, the CV→LB gap band, a hover crosshair, and click a point to open its experiment.

**Attention**
- Badges show the gate count as a number and a dot for errors. Status always has a shape, never colour alone.
- The window title reads like "⏸ titanic · 2 gates", with the X11 urgency hint on pings.
- Clicking a notification opens that gate.
- Snooze for 1 h or until morning, and mute per competition. Quiet hours are shared with Slack.
- Veto countdowns show in the sidebar row.

**Competitions**
- Rename the display name; the slug never changes.
- Pin and reorder with Alt+↑ / Alt+↓.
- Archive finished competitions as read-only.
- A deadline chip turns amber at 7 days and red at 48 h, with a reminder for final picks.

**Safety**
- Actions apply immediately, with an undo toast and Ctrl+Z.
- A stale change shows "changed elsewhere, reloaded".
- Raising spend or autonomy shows the before/after in a confirmation. Lowering it is one click.
- Pause all with Ctrl+Shift+.
- Decisions are attributed, e.g. "Approved via Slack 14:02".

**Onboarding**
- Every empty state has exactly one primary action.

**Accessibility**
- An always-visible focus ring and targets of at least 24×24 px.
- Reduce motion: auto, on or off. Auto means on while on battery.
- The colour tokens are contrast-checked (text 4.5:1, UI 3:1).

**Persistence**
- Window geometry and pane widths.
- Per competition: the last pane, the scroll position (only when not following the tail) and the ledger view.
- Composer drafts and the last-seen marker survive restarts.
- State is restored in the first frame, with no visible jump.

**Power**
- On battery: no animations and a 60 fps cap.
- When unfocused, redraws are grouped to once a second. When minimised, nothing is drawn.
- Timers tick once a second, and once a minute after an hour.
- The transcript's memory is capped, and older items are loaded back on demand.

## v1.1

- Custom themes in `themes/*.toml`, plus a high-contrast theme.
- On windows narrower than ~1200 px, the right pane overlays the transcript.
- A default pane per competition.
- A key-recorder UI.
- `hk://` deep links, handled through the single-instance socket.
- "Quote into idea" and "Quote into direction" from selected text.
- A wrap toggle for code blocks.
- Linked highlighting between the chart and the ledger.
- Compare two experiments side by side.
- A best-so-far sparkline in each sidebar row.
- One soft sound for pings, off by default.
- Competition notes, with "promote to direction".
- Sample-data mode: a replay of the mock Titanic run.
- Screen-reader basics through AccessKit.
- A composer outbox that sends once the service is back.
- A perf overlay on a hidden key.

## Later

- Paced one-time tips.
- Split view.

## Rejected as bloat

Theme editor or gallery, colour per competition, detachable windows, tab groups, a phone-width layout, rewind or fork, dictation or text-to-speech, pivot tables, SQL, custom chart types, chart image export, a separate notification centre, email, deleting a workspace from the app, tags or folders, guided tours, a "what's new" dialog.

## Settings (`~/.config/hk/app.toml`)

| Page | Setting | Values (default) |
|---|---|---|
| General | `on_launch` | last \| overview (last) |
| General | `default_view` | transcript \| overview \| ledger (transcript) |
| General | `follow_tail` | true |
| General | `collapse_tools` | true |
| General | `time_format` | relative \| absolute (relative) |
| General | `clock` | 24h \| 12h (24h) |
| Appearance | `theme` | dark \| light \| system (dark) |
| Appearance | `accent` | `#e17051` |
| Appearance | `ui_font` / `ui_size` | (17) |
| Appearance | `mono_font` / `mono_size` | (14) |
| Appearance | `density` | compact \| default \| comfortable (default) |
| Appearance | `zoom` | percent (100) |
| Appearance | `transcript_width` | (default) |
| Appearance | `reduce_motion` | auto \| on \| off (auto) |
| Appearance | `high_contrast` | false |
| Notifications | `desktop` | pings \| pings+posts \| off (pings) |
| Notifications | `only_unfocused` | true |
| Notifications | `sound` | off \| soft (off) |
| Notifications | `quiet_hours` | shared with Slack |
| Keyboard | `preset` | default \| vim-lists, plus the bindings |
| Data | `score_precision` | auto \| n (auto) |
| Data | `chart_range` | 24h \| 7d \| all (7d) |

Settings in the file only: `themes_dir`, `keymap.toml`, `unfocused_hz = 1`, `battery_fps_cap = 60`, `transcript_mem_items = 5000`, `scroll_speed`, `smooth_scroll`, `font_features = ["tnum"]`, `perf_hud`, `log_level`, `socket_path`.

The rule that raising spend always asks for confirmation is not a setting.

## Ten details that make it feel finished

1. The "since you last looked" divider carries its summary.
2. A new champion's ledger row flashes for 600 ms (skipped when reduce motion is on).
3. Digits are fixed-width, so numbers don't shift as they change.
4. Clicking a score copies it at full precision. Ctrl+C on a row copies "E-142 · lgbm+te · 0.81234".
5. Typing an experiment id in the palette jumps straight to it.
6. Gate cards show a countdown ring and the exact diff. Enter approves, and an undo toast follows.
7. When the service fails, its pill shows the last 5 log lines and "Copy diagnostics".
8. Searching settings scrolls to the setting and highlights it for 1.8 s.
9. Reopening the app lands exactly where you were.
10. The window title and taskbar urgency often make opening the app unnecessary.

## What to borrow from OpenCode-Rune (MIT, © 2026 Anomaly)

These are patterns and state machines; code is copied only with attribution in THIRD_PARTY_NOTICES.

| Feature in OpenCode-Rune | What we take |
|---|---|
| `find` | A whole-transcript index, cached per message |
| `history/message_nav` | Next/previous navigation that knows when you've scrolled |
| `restore` | Saving once changes settle, drafts with undo, restoring position in the first frame |
| `session-menu` | Rename in place, mute and hide, delete held behind an undo toast |
| `settings` | The two-pane screen and a search index shared with the palette |
| `switcher` | The palette's ranking |
| Shortcuts page | The key recorder with chords and conflict refusal |
| `notifications` | Notify only while unfocused, open the target on click, a cap on how many are kept |
| `timeline-extras` | The todos card (our stage card) and the question dock (our interview cards) |
| `inbox/send_failed` | The composer outbox |
| `panels` | Saving and resizing panes |
