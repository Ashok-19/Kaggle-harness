Adds Google Colab as a second compute platform, under a compute-unit budget enforced in code. The lane is off until you run `hk colab on`.

## New

- **Colab compute lane** (through google-colab-cli). Colab runs:
  - **GPU overflow:** when the Kaggle GPU lane is busy or the weekly quota means waiting more than an hour, a GPU experiment runs on a Colab T4 (high-RAM when available).
  - **Bigger accelerators:** an idea tagged `accel:L4` runs on Colab automatically; `accel:A100`, `accel:H100`, `accel:G4` and the TPUs ask for your approval first (a `colab_run` gate).
  - **High-RAM CPU:** an idea tagged `mem:high`, or a Kaggle run that died of out-of-memory (retried once), runs on a Colab high-RAM CPU VM.

  CPU work otherwise stays on free Kaggle kernels, and code competitions never use Colab.
- **Budget:** at most 180 compute units a month, and at least 20 always left in your balance.
  - Spending is paced across the month.
  - At most 3 harness VMs run at once, and at most 1 GPU/TPU VM. These caps were measured: the account holds 4 sessions in all, yours included, and a second T4 was refused.
  - Every job reserves its units before a VM exists and settles them when the VM stops.
  - A watchdog stops a VM that runs past its time or its units.
  - The harness never buys units.
- **Your Kaggle token on Colab:** uploaded to each fresh VM, kept on tmpfs only while the data downloads, and deleted before any experiment code runs. That code runs as an unprivileged user where possible.
- **No forgotten VMs:**
  - `colab new` runs detached, so a slow assign never blocks the loop.
  - A VM that Colab assigned during a failed request is found and released by endpoint.
  - A sweep stops any harness VM without a live job.
  - Your own Colab sessions are never touched.
- **Live-tested:** `hk colab selftest` on a real Colab VM. It cost 0.03 CU; the token was gone before the job ran, which ran as an unprivileged user; the output was fetched, the VM stopped and the units settled.
- **`hk colab`** commands: `status`, `on`, `off`, `rate <machine> <cu>`, `sweep`, `release <endpoint>`, `unblock`, and `selftest` (a 20-second CPU job through every phase, about 0.01 CU).

Measured rates in compute units per hour:

| Machine | CU/h |
|---|---|
| CPU | 0.08 |
| CPU high-RAM | 0.26 |
| T4 | 1.24 |
| TPU v5e1 | about 3.3 |

Set the others with `hk colab rate`. See `docs/colab.md`.

## Setup

If your router's DNS refuses `*.colab.dev` (a Colab VM then starts but can't run code), route that one domain to public DNS:

```bash
sudo mkdir -p /etc/systemd/resolved.conf.d
printf '[Resolve]\nDNS=8.8.8.8 1.1.1.1\nDomains=~colab.dev\n' | sudo tee /etc/systemd/resolved.conf.d/colab.conf
sudo systemctl restart systemd-resolved
```

Then:


1. Install the CLI: `uv tool install google-colab-cli`
2. Sign in once in a terminal: `colab usage`
3. Turn the lane on: `hk colab on`
4. Optional end-to-end check: `hk colab selftest`

## Install

```bash
sudo apt install ./kaggle-harness_0.1.7_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.7_amd64.deb.sha256`.
