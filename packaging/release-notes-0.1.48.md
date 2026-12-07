## 0.1.48

- **`hk rerun` of a GPU notebook's reproduction runs on a GPU.** The command-line rerun ran its kernels on a CPU only, so rerunning a reproduction of a GPU notebook (CASMI's 0.524 trunk) again measured only the CPU fallback. Such a rerun is now queued for the daemon's lanes, which give it the notebook's GPU. Reruns of other experiments still run directly, as before.
