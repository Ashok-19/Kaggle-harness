## 0.1.52

- **Kernels you stop and re-run on Kaggle are tracked.**
  - When a full run is cancelled on Kaggle well before its timeout, the harness no longer records a failure or starts a debug round. It holds the lane, without taking a lane slot, and notifies you.
  - If you re-run the same kernel on Kaggle within 24 hours, the harness adopts that run and scores it like any other.
  - If you don't, the run is recorded as "stopped on Kaggle", which doesn't count against the idea's family.
  - The cancel is judged on the kernel's own runtime, so a long wait in Kaggle's GPU queue isn't mistaken for a timeout.
- **`hk adopt <comp> <exp>`** picks up your Kaggle re-run of a kernel whose run was already recorded. A new experiment tracks that kernel and scores it. The command refuses when the kernel shows no re-run, or when another experiment already tracks it.
- A held lane takes neither a lane slot nor the GPU slot, so other runs aren't blocked while the harness waits for your re-run.
