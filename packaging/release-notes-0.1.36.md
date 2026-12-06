## 0.1.36

- **Claude usage is no longer rationed across the week.** The harness used to spread its 7-day share evenly over the week and hold work that was only "ahead of schedule", even with most of the allowance unused. It now uses whatever is left, and waits only at a real limit: the 7-day share you set for it, the 5-hour cap, a reached plan limit, or an overage stop.
- The Usage panel shows the share as a flat line, and the 7-day meter marks the share instead of the old curve. The Slack digest says "Claude 7d X% of the Y% share".
