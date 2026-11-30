A reliability release for running several competitions at once. A code audit found 18 ways competitions could block, starve or overwrite each other; all are fixed. The app also gains an Objective view and a Colab card. Upgrade if you run 0.1.14 or earlier.

## Fixed: competitions no longer block or starve each other

- **A competition's loop never waits for a shared resource.** A tick that needs a Claude slot or a Kaggle session that's busy now tries again on its next tick (about 30 s later). It used to wait up to hours, and while it waited it collected nothing, so its finished kernels kept their sessions.
- **Kaggle sessions are shared fairly.** While another competition is waiting for a session, each competition may hold at most its share of the 5 CPU sessions (3 of 5 with two competitions). The same rule covers GPU sessions (1 of 2).
- **Claude slots are shared fairly too.** While another competition is waiting for a slot, each competition may hold at most its share of the 3 Claude slots. A competition's loop (its auditor or strategist) gets the next free slot ahead of background worker rounds, so a busy competition can't hold another's audits back.
- **"Keep one session free" is checked atomically.** It applies to analyses and public imports. Two analyses can no longer both take the last sessions.
- **Sessions of finished kernels are released even when nobody polls them.** Every 5 minutes the service checks each held kernel. A finished kernel's session is freed, and so is one Kaggle no longer knows. This covers paused competitions, interrupted submission assemblies and abandoned audit shards.
- **A kernel that vanished or ran past its limit ends its lane.** A queued kernel is never counted as overdue. This covers builds, verifies and tabular runs. Before, the lane waited for it forever.
- **Colab jobs of a paused or closed competition still stop on time.** A global watchdog ends them, and a job whose start was interrupted no longer counts against the VM cap.
- **Status checks don't queue behind long uploads.** Kaggle CLI transfers (push, pull, download, upload, submit) have their own lane.

## Fixed: no lost or duplicated work

- **No lost updates on shared state.** Objective state, the idea list and the shared tool library are each updated under a file lock. A long public-tracker pass no longer undoes a probe's "last scored" record. Two ideas can no longer get the same id.
- **The experiment lock is a real lock.** The app's Finish button and the loop can no longer drive the same experiment at once.
- **A push interrupted by a restart is adopted, not repeated.** This applies to builds, verifies and audit shards: if Kaggle already holds exactly our code, the harness takes that kernel over instead of pushing it again, and an adopted verify or audit kernel keeps the salt ids it was pushed with.
- **One LB probe at a time per competition**, automatic or from the app. A second champion's probe waits for the first.
- **Planning checks that save state run only with a Claude slot free.** These are the minor-gain trap, the gap strategist, the post-close sweep and diverge counting. Before, a busy slot could mark them done without running them.
- **Background planning is per competition.** One competition's strategist no longer blocks another's, and a crash can't leave planning switched off.
- **A worker ending in one competition wakes only that competition's loop.**
- **Long kernel names no longer collide.** Names over Kaggle's 50-character limit now end in a short hash.

## Security

- **Worker files are read through a single file descriptor.** The descriptor is opened without following symlinks and its real path is checked. A worker can no longer swap a file for a link to the hidden audit salts between the harness's check and its read. Lint now reads the code from that snapshot, not from the path.

## New in the app

- **An Objective view** for exact-objective competitions. It shows the goal, the champion per task, refuted dead ends and the shared tool library.
- **A Colab card on the Compute screen**, with the month's compute units, the balance and the harness's VMs.
- **Large submission zips are assembled on Kaggle**, and the automatic probe runs off the loop.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.15_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.15_amd64.deb.sha256`.
