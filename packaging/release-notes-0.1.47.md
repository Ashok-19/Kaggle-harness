## 0.1.47

- **Reruns keep the GPU.** A harness rerun of a GPU notebook's reproduction now keeps the GPU. Before, `rerun:e0007` on CASMI would have run on a CPU again and only measured the fallback.
