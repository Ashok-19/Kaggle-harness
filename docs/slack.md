# Slack: messages and the `/hk` command

The design comes from an Opus review with web research (2026-11-28). The user approved:
- Socket Mode with a polling fallback;
- all the proposed commands;
- the new message style;
- a 60 s undo for 👍 on irreversible gates.

## Bugs fixed first

- **Quiet hours.** They used to drop alerts, critical ones included. Now quiet hours only defer non-critical posts and send them as one batch when quiet hours end.
- **Duplicate posts.** Plan proposed, plan applied, first plan set and phase change each posted twice. Each event now posts once.
- **Single owner.** Only one process owns Slack input. It holds an O_EXCL lock at `hk_home/locks/slack.lock`, reclaimed if its pid is dead. Other processes only post.
- **Gate reactions.** 👍 (`+1`/`thumbsup`) approves and 👎 (`-1`/`thumbsdown`) rejects, with skin tones accepted. (Done.)

## Transport

**Socket Mode, from the laptop.**
- The app-level token `xapp-…` (scope `connections:write`) opens a websocket via `apps.connections.open`; nothing is exposed publicly.
- Slash commands arrive as envelopes of type `slash_commands`. Button clicks arrive as type `interactive`, and messages and reactions as type `events_api`.
- Every envelope is acked within 3 s. A fast answer goes in the ack itself; slow work answers later via `response_url`.
- On `disconnect` (`warning` or `refresh_requested`) the harness reconnects with jittered backoff: it opens the new connection first, then closes the old one.
- After every reconnect, one catch-up poll runs. If the socket has been down for more than 2 min, the harness falls back to 30 s polling until it reconnects.
- Duplicate deliveries are dropped by `event_id` and message `ts`.

**Implementation.**
- Dependencies: `tokio-tungstenite` with rustls (ring provider) and `futures-util`.
- `apps.connections.open` goes through the existing curl-over-stdin client.
- The `wss://` URL is never logged.

**Plain-text commands still work.** `hk status` and friends, typed as messages, use the same parser. Slack doesn't allow slash commands inside threads.

**Authorization.**
- A command or click counts only if `user_id`, `team_id` and `api_app_id` all match the config.
- Gate status is re-read when a button is clicked, so a stale button answers "already decided".
- Anyone else gets an empty ack and nothing happens.

## Commands

`/hk` takes subcommands. Queries answer only you (ephemeral). Actions leave a receipt in the channel.

| Command | What it does |
|---|---|
| `/hk` or `/hk status [slug]` | One line per competition: phase and paused state, champion holdout/LB, gap to the top 3, open gates, running Kaggle jobs, GPU hours, submissions left today. With a slug it also shows the last 3 LB probes and their CV→LB gap. |
| `/hk gates` | Open gates, each with Approve and Reject buttons. |
| `/hk idea <slug> <text>` | Queues one of your ideas through the usual idea checks. Text is capped at 1000 characters. |
| `/hk ideas <slug>` | The top 5 queued ideas, plus any of your ideas that are overdue. |
| `/hk plan <slug>` | The current bet, plus any pending plan change with Veto and Apply-now buttons. |
| `/hk pause\|resume <slug\|all>` | Pause takes one tap. `resume all` asks for confirmation. |
| `/hk ledger <slug> [n≤15]` | The last N runs. |
| `/hk digest [slug]` | The digest, right now. |
| `/hk usage [share X]` | The pacing state. Lowering the share takes one tap; raising it asks for confirmation. |
| `/hk limits [profile] [for 2h\|until 18:00]` | A temporary compute-limits override that expires. Lowering takes one tap; raising asks for confirmation. |

**Confirmation rule.** An action that reduces spend or autonomy takes one tap. One that increases spend, compute limits or autonomy asks for confirmation (a Block Kit confirm dialog with `style: danger`).

**Not built.** No `ask` (it would spend Claude usage outside the pacing curve), no `kill` (pause is enough), no App Home, no modals.

## Message style

**Shape of a message.**
- The first line says the competition, what changed, and the number that matters as a delta. That line is also the `text` fallback, so it is what a phone notification shows.
- Then at most 2 more lines, plus one grey context line.
- Experiments are written as their id plus a 3–6 word idea label.
- Scores use metric precision. Times are local (`<!date^…>`).
- No "hk " prefixes and no brackets.
- Text written by an agent is escaped (`&<>`), capped at 200 characters and placed under a label. Buttons only ever come from harness code.

**Three levels.**
- **Ping** (@-mention, ignores quiet hours). For things that need you:
  - gates and final picks
  - finals failed, worker killed
  - a data change, competition not entered
  - repeated loop errors
- **Post** (top-level, no mention; held and batched during quiet hours). For champion, LB score, plan applied and phase change.
- **Thread** (a reply under the competition's daily parent post). For submissions, governor pauses and idle notices (once per streak), git refusals, bank pruning, and blocks being lifted.

The user sets the channel to notify on mentions only, so only pings buzz the phone.

**Batching.** Events for the same competition within 2 min merge into one message.

**Decided gates.** The original message is edited in place (`chat.update`), for example "✓ Approved 14:02 via 👍".

**Irreversible gates** (submissions, the mission contract). A 👍 becomes final after 60 s; removing the reaction within that window cancels it. Buttons apply immediately. A pending 👍 lost to a service restart is reported once after the restart ("approve again"). A kickoff gate can't be approved from Slack unless its must-confirm fields were confirmed in the app; the refusal is posted.

**Only when away** (`notify.away_only`, default on). While the app had focus in the last 10 min (`app.presence` heartbeats), Posts and Thread replies are held; once that window lapses, held messages about competitions you haven't looked at in the app since (`comp.seen`) go out, folded per competition. Pings and urgent kinds (kernel or run failures, final-pick and deadline escalations, auth or usage stops, overage) always go at once. With the app closed everything goes to Slack as before.

**Limits.** The outbox holds at most 200 messages (more fold per competition into one). A failed send is retried 3 times (2 s, 8 s). The Socket Mode connection is pinged every 30 s and reconnects after 60 s of silence. Open gates older than a day turn the daily digest into a ping and show their age.

**CV→LB transfer band.** An LB message shows the gap against the usual gap from earlier probes. It warns when the gap is more than 2σ off.

**Digest.** Four lines:
1. Headline: champion, LB, gap.
2. Runs, promotions, failures with their causes.
3. What needs you, with buttons.
4. Claude usage against pace, and GPU hours.

## Setup (user)

1. Turn on Socket Mode and create an app-level token with `connections:write`. Or paste the manifest from `hk slack manifest`.
2. Create the slash command `/hk` (no URL).
3. Turn on Interactivity (no URL).
4. Add the bot scope `commands`, keeping `chat:write`, `groups:history`, `groups:read` and `reactions:read`.
5. Turn on Event Subscriptions with the bot events `message.groups`, `reaction_added` and `reaction_removed`.
6. Reinstall the app, then run `hk slack setup` again. It asks for the app token, team id and app id; the app token prompt hides what you type.

## Sources

- docs.slack.dev/apis/events-api/using-socket-mode
- docs.slack.dev/interactivity/implementing-slash-commands
- docs.slack.dev/interactivity/handling-user-interaction
- docs.slack.dev/reference/app-manifest
- docs.slack.dev/reference/methods/chat.postMessage
- docs.slack.dev/reference/block-kit/composition-objects/confirmation-dialog-object
- docs.slack.dev/changelog/2025/05/29/rate-limit-changes-for-non-marketplace-apps
- docs.rs/crate/tokio-tungstenite/latest/features
