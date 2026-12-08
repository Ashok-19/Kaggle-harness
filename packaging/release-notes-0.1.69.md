## 0.1.69

**Runs held only by a pending leak scan are released once the scan comes back clean.** A run that mounts a public input whose leak scan hasn't finished is provisional. Until now it stayed provisional even after every scan finished clean. If it would have beaten the champion, the harness asked you to approve an LB probe it didn't need, which spent one of the day's submissions.

- On each tick, every waiting provisional run is checked against the latest scans. If every input scanned clean and nothing needs masking, the run is cleared: no probe, no gate. If it would have promoted, it's promoted on the same terms as a passed probe: the champion it was compared with still holds, and it scores better.
- A run whose scan found an unknown input (e.g. model weights) or holdout units to mask still waits for its LB probe.
- When the reason a run is waiting changes (e.g. "scan pending" becomes "can't be checked"), the record shows the new reason.
