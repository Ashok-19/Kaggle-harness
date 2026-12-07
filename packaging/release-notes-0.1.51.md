## 0.1.51

- **Fallback records name the GPU notebook.** When a run reproduces several public notebooks, its fallback record now names the one that needs the GPU, not the first one listed. Corrections are limited to one per notebook and cause, so this stops two GPU corrections being queued for the same notebook. It showed up on the self-audit's first live pass (CASMI e0010).
