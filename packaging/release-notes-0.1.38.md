## 0.1.38

Public notebooks can now really be reproduced:

- **A notebook's own inputs are attached.** When an idea reproduces or builds on a public notebook (named, or "the strongest public notebook"), the harness reads which datasets, notebook outputs and models that notebook mounts. It asks you once per notebook with a "Notebook inputs" card (Allow / Run without). Allowed inputs are mounted in every experiment, rerun, reseed and submission notebook built on it. The idea waits for your answer while other ideas keep running.
- **Workers are told exactly what is mounted and where**, and the lint accepts reads from those inputs (still refusing anything else under `/kaggle/input`).
- **The environment line describes the Python workers actually use** (the harness's, with numpy and pandas), instead of telling them to guard imports they have.

Smaller fixes:

- An experiment you stopped reads "stopped by you; its idea is back in the queue", not "failed".
- Kickoff, final-pick, setup and research notices no longer mention files or terminal commands.
- Tests that need a machine capability (jails, user systemd, a GitHub login, non-root) now skip with a reason where it is missing, so a red test run always means a real bug.
