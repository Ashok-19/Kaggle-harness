Exact-objective workers can now see and build on the current best artifact for their task. They used to see only its cost.

## New

- **Champion access.** Workers get the verified champion of their task:
  - **Locally,** as a read-only view built from existing local copies. Each view is sha-checked and capped in size, and nothing is downloaded.
  - **Inside the Kaggle build,** through `hk.champion_path(task)` and `hk.champion_info(task)`.
- **Champion carrier.** One private Kaggle dataset per workspace (`<user>/hk-<slug>-champions`) keeps a salt-free copy of every champion that no build kernel of ours serves. A public notebook that is deleted or replaced can no longer take a champion away.
  - It is uploaded from local copies only and never created public. The CLI allowlist refuses the public flag, and privacy is read back before and after every version.
  - It syncs after promotions and at service start.
- **No-change builds are caught early.** A build that only reproduces banked bytes gets one more round and is then recorded as "no change", without spending a verify kernel.

## Security

- A build kernel may attach only our own build kernels, the champion's public notebook, or the workspace's carrier. Kernels whose scripts hold audit salts are refused.
- Build, verify, ingest and re-verify kernels no longer let an attached output pose as the competition data.
- Public-derived artifacts keep their attribution (`derived_from`), and the licence gate checks the whole chain.

## Fixed

- **Dataset status:** Kaggle answers 403 for a dataset that doesn't exist yet. The carrier's first create now confirms this against your own dataset list.

See `docs/champion-access.md` for the design.

## Install

```bash
sudo apt install ./kaggle-harness_0.1.3_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.3_amd64.deb.sha256`.
