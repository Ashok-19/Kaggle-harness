The harness now keeps itself moving and tells you plainly when it needs you.

## Runs on its own

- **No more silent stalls.**
  - When the loop waits, the app shows why, at the top of the competition and in its menus, and says whether you need to do anything.
  - A wait that isn't on you and lasts 12 hours sends one heads-up.
- **Adapter competitions:**
  - Drafts wait out Claude usage pauses, and only real attempts count toward the 3 tries.
  - If every try fails, one "Adapter drafts failed" approval asks whether to try again.
- **An idea that keeps failing with the same harness error** is set aside after 3 tries, with one notice. It no longer blocks every idea behind it.
- **The label-isolation data kernel** retries by itself after a 6-hour cooldown instead of needing a file deleted.
- **A run that needs a Colab-only machine** waits at most 6 hours, then tries Kaggle.
- **The Colab lane** unblocks by itself once a stray Colab VM is gone.
- **Claude Code updates** no longer trip a failing version check. The per-run safety check still guards every run.

## Friendlier app

- **"Pause all" no longer pauses everything by accident.**
  - It sits in the title bar next to the window buttons and now takes two clicks.
  - When everything is paused, it becomes **Resume all**. Before, it showed "All paused" with a play icon but paused again when clicked.
- **Pause reasons are plain sentences.** "Paused by you" comes with a Resume button.
- **Old data is never shown as current.**
  - A failed refresh says so, with Retry.
  - When the service isn't connected, panes say so instead of "Loading…".
- **Claude usage:** the panel and the service compute the pacing curve the same way, Reload shows its progress, and pacing fields always read as percents.
- **Clearer wording throughout:**
  - No raw run ids, method names, JSON or "row(s)".
  - Deadlines read "4m 12s".
  - "Rejectd" is fixed.
  - Errors are cut to their first cause.
  - Disabled buttons say why.
- **Notices point to the app instead of `hk` commands**: the overage stop, an idle queue, the refit choice and the entry check.
