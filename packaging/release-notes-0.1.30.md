Upgrade from 0.1.29, then restart the service and the app.

## New

- **The Live tab is a live chat for each run.**
  - Every tool call is its own line, with what went in and what came back. Failed calls are red and open, with their error.
  - Thinking shows as it happens, with its token count.
  - A run panel on the right shows:
    - the context used against the session limit;
    - tokens in, out and cached;
    - turns, tools, model, effort, engine and limits.
  - A picker lists every run of every role. Live no longer flips between two runs that are active at once.
- **Claude usage stays current.**
  - The usage panel has a **Reload** button and shows how old the reading is.
  - It warns when a window reset has passed since the reading, instead of showing "resets in 0s".
  - While the app is open, it re-reads the usage every 2 minutes. The service also checks on its own, more often while work is waiting on usage.
  - The check asks the installed `claude` for the account's usage and makes no model call.

## Changed

- **Agents compact later.** Every role now restarts from its checkpoint at 300k tokens of context, up from 60k to 150k, so long runs stop less often. Context clearing scales with the new limit.
