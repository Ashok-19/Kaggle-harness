## 0.1.37

Fewer things that need you:

- **Earlier work is approved in the app.** After `hk prior-work import` reads your earlier work, a gate opens in the app and Slack ("Use it" or "Discard"). It no longer takes a CLI command.
- **A hand-edited adapter no longer stalls a competition.** If adapter.py changes after you approved it, the harness keeps your edit as `adapter.edited-<time>.py`, puts the approved version back, and tells you. Experiments keep running.
- **The champion carrier turns itself back on.** If its dataset was ever read back as public, the carrier stays off and re-checks every hour. Once you make the dataset private on kaggle.com, it comes back on by itself. You no longer edit a state file.
- **The Overview header says "N working · M waiting".** A loop that is held no longer counts as running.
