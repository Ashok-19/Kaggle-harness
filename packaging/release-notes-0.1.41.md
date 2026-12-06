## 0.1.41

- **The "Earlier work" card really opens now, even while a competition is paused.** The service visits paused competitions for cards that need you (no compute, digests or pushes).
- **Local Python stays light.** numpy/scikit-learn thread pools are capped: the harness's own local helpers to their budget's cores, workers' local checks to their CPU limit. Uncapped, every process started one thread per machine core and they fought over the CPU.
- **Tests run 13× faster** for the same reason (the harness suite went from 15 min to 69 s).
