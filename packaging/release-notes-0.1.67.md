## 0.1.67

**Declared inputs really attach now.** Since 0.1.61, a worker could list an allowed public input in `experiment_submit` `inputs`, and the tool answered "Attached". But when the worker session ended, the harness saved its own copy of the experiment record from before the session, which erased the declaration. The lint then refused the input's mount paths, and the run was blocked. On CASMI this blocked e0045, e0047, e0054 and e0056 (the PubChem pool, the RDKit wheel, the candidate tier).

- Saving an experiment record never drops an input already declared for it. A test covers the declare, then stale save, then lint sequence.
- **Blocked ideas come back.** A run blocked by a harness fault never tested its idea, so the idea is requeued instead of closed (once; one that blocks a second time stays closed). Ideas already closed this way are requeued once on upgrade.

**Leak scans finish sooner.** Every public input waited behind one scan kernel of up to 20 inputs, which could run past its 5 h limit. Analysis kernels held back inputs (the RDKit wheel included) until their scan was clean, so they failed.

- Scans run in batches of 4, with up to 2 kernels at once. A Kaggle session always stays free for builds and runs (the scan push used to keep none).
- An input whose batch failed or timed out is rescanned alone, with the whole Kaggle session, so one huge library no longer delays the rest.
