## 0.1.45

- **Public-notebook reproductions get the time they need.** In a code competition, an experiment that runs a public notebook's pipeline skips the 30-minute smoke, and its full run gets the notebook time limit (9 h for CASMI).
  - On CASMI, e0007 reproduced the 0.524 notebook faithfully, but it ran out of time and fell back to the baseline. Both its smoke and its 3-hour run would only have measured that fallback.
- **A smoke that times out without crashing is a long run, not a failure.** When the platform cancels a smoke after it ran its whole budget, the run goes straight to a full run sized to the notebook limit, instead of being sent back as broken.
- **Experimenters are told their time limits:** the smoke and full-run limits, or that the run is a long one.
