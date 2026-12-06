Upgrade from 0.1.30.

## Fixed

- **Adapter competitions no longer stall before their first experiment.**
  - The harness now drafts the adapter by itself. Before, the loop waited for `hk adapter draft`, which the app had no button for.
  - If a draft fails, it tries again, up to 3 times, 2 hours apart.
  - When the adapter's self-test passes, its approval gate opens by itself and you are notified in the app and on Slack.
  - Once you approve it, the loop builds the split and starts experimenting.
- **The live Claude usage check failed right after a 5-hour reset** with "no five_hour utilization in the reply". The reading then stayed out of date. A window with no use since its reset now counts as 0% used.
