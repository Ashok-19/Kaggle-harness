## 0.1.40

- **Notebook inputs are read from the path Kaggle really uses.** A check on a real kernel showed all 24 inputs of the top CASMI notebook mount at `/kaggle/input/datasets/<owner>/<slug>` (notebook outputs at `/kaggle/input/notebooks/<owner>/<slug>`), and none at the old `/kaggle/input/<slug>`. Workers are now given that path first.
- **Experiment kernels find the competition by its name**, so an attached public input can never be mistaken for the competition's data.
- **Earlier work that was never answered now gets its card.** Work imported before the "Earlier work" card existed was silently ignored. Its card now opens by itself (even while the competition is paused): Use it, or Discard to delete the copy for good.
