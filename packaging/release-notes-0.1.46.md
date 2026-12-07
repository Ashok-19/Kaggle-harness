## 0.1.46

- **Reproductions of GPU notebooks get a GPU.** The harness now keeps each public notebook's GPU setting from its Kaggle metadata, and reads it again for notebooks indexed earlier. An experiment that runs a GPU notebook's pipeline gets a Kaggle GPU for up to the notebook limit, instead of a CPU.
  - On CASMI, e0007 ran the 0.524 notebook on CPU. Its pipeline stopped at a GPU check (`nvidia-smi`) and fell back to the baseline (0.38176). e0008 failed the same way.
