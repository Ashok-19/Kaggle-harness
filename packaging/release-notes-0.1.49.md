## 0.1.49

- **Reruns that fix a measurement run first.** A harness rerun (the GPU copy of a GPU notebook's reproduction, or a rerun after a CV change) now goes ahead of new ideas. Before, the "try every family once first" order counted CASMI's CPU fallbacks as real runs of the 0.524 family, so its GPU rerun waited behind three newer ideas.
- **A GPU notebook's rerun doesn't wait for a lane.** When every lane is busy with multi-hour CPU runs, such a rerun may take one extra lane. It has no worker, so it spends no Claude tokens, and it only starts while the GPU slot is free.
