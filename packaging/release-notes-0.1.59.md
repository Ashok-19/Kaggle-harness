## 0.1.59

**A rescan really starts now.** 0.1.58 put an outdated scan's inputs back in the queue, but the new scan kernel got the same name as the old one, because the name was a hash of the inputs alone. Kaggle's guard refused to push over the kernel still running, and the push was retried every minute with no limit.

- The scan kernel's name now also includes the split and the scan rules version. A rescan under new rules or a new split gets its own kernel and starts at once.
- A refused push now counts as a try. After 3 tries the inputs get an unknown verdict, which keeps the runs that use them provisional, instead of being retried forever.

This works the same on every holdout-judged competition.
