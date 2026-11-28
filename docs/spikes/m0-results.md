# M0 spike results (2026-11-28)

These spikes were run on the user's machine (Ubuntu, kernel 6.8, `claude` 2.1.332, `kaggle` CLI 2.2.5) to test the riskiest assumptions in [architecture.md](../architecture.md) before writing harness code. Usernames and tokens are left out.

## Spike 1: a Claude worker on the subscription, isolated

**Command shape tested:**

```
env -u ANTHROPIC_API_KEY CLAUDE_CODE_DISABLE_CLAUDE_MDS=1 CLAUDE_CODE_DISABLE_AUTO_MEMORY=1 DISABLE_AUTOUPDATER=1 \
claude -p --output-format stream-json --verbose --model sonnet --effort low \
  --system-prompt "<role prompt>" --tools "<list>" --setting-sources "" \
  --settings <our settings.json with our hooks> --strict-mcp-config --mcp-config <empty> \
  --no-session-persistence --max-turns N "<brief>" < /dev/null
```

| Check | Result |
|---|---|
| Subscription login works without `--bare` or an API key | **Yes.** `system/init` shows `apiKeySource: "none"`; the run succeeded. |
| `--setting-sources ""` still applies hooks from `--settings` | **Yes.** A `UserPromptSubmit` hook's `additionalContext` reached the model: it answered with the injected goal value. |
| Base context size | About **1,000 tokens** (`cache_creation_input_tokens` 1,037) with `--tools ""` and a one-line system prompt. Very lean. |
| User config leakage | User MCP servers, user skills and plugins are gone. Still listed: built-in plugins (agents-md, telemetry, privacy, plugin-authoring), 24 bundled skills, 6 built-in agents and 60 slash commands. With no Skill or Agent tool enabled they are inert, but the fail-closed check must allow-list these built-ins. |
| RTK hook (user settings) | Not loaded: user settings are excluded by `--setting-sources ""`. Still to do: add a canary in M1, a command whose output RTK would visibly change. |
| `--safe-mode` | **Don't use.** It also drops *our* `--settings` hooks (the goal injection was lost), and it still listed built-in plugins. |
| Usage telemetry | A `rate_limit_event` arrives in the stream with `five_hour` and `seven_day` utilization (e.g. 0.47 / 0.49) and `resetsAt`. This is the input the usage governor needs. `result` carries token usage and a cost estimate. |
| Cache TTL | `ephemeral_1h_input_tokens` is used for this headless call. |

## Spike 3: sandboxing workers

| Approach | Result |
|---|---|
| Claude Code built-in sandbox (`sandbox.enabled`, bubblewrap) | **Fails closed on this Ubuntu.** Every Bash call errors with `apply-seccomp: write /proc/self/setgroups (nested userns is capability-restricted)`. The cause is `kernel.apparmor_restrict_unprivileged_userns = 1` (Ubuntu 24.04 default) together with the `bwrap-userns-restrict` AppArmor profile. `enableWeakerNestedSandbox` doesn't help. It is safe, but unusable. |
| Permission deny rules + `dontAsk` | **Work** for file tools: Read on a denied path was refused. |
| **Harness-level bubblewrap jail** around the whole `claude` process (`bwrap --ro-bind / / --tmpfs <secret dirs> --tmpfs ~/.kaggle --bind ~/.claude ~/.claude --bind <work> <work> ...`) | **Works.** The login still works. The secret directory and `~/.kaggle` look empty, writes outside `work/` fail with "Read-only file system", and writes inside `work/` succeed. |

**Decision:** workers run inside a harness-owned bubblewrap jail. Claude Code's own sandbox stays off (`sandbox_enabled: false`). Changing the system AppArmor policy would be the user's call, and isn't needed.

**Known limit:** `~/.claude` must be writable inside the jail for the login and session state, so a worker's Bash could read the user's Claude credentials. The threat here is a misbehaving model, not an attacker, so this is accepted for M1. We'll revisit with a per-worker `CLAUDE_CONFIG_DIR` holding only the credential file.

## Spike 2: the Kaggle loop

| Check | Result |
|---|---|
| Push a private CPU script kernel | `kernels push -p dir` works. COMPLETE about 25 s after push. |
| CPU kernel environment | 4 CPUs, **33.7 GB RAM**, 20.9 GB free in `/kaggle/working`, Python 3.13, sklearn 1.6.1, numpy 2.1.3, pandas 2.3.3. |
| Fetch output | `kernels output <ref> -p dir` downloads the output files and the log. |
| Verify visibility after push | `kernels pull <ref> -m` returns `kernel-metadata.json` with `is_private: true` and the exact `docker_image` digest, which **can be pinned**. |
| Batch status via `kernels list --mine --format json` | **No status field** (only author, lastRunTime, ref, title, totalVotes). Status needs per-kernel `kernels status` calls. |
| T4×2 GPU (`--accelerator NvidiaTeslaT4 -t 600`) | Got 2× Tesla T4 (15 GB each). The run lasted about 3.6 min from push to COMPLETE and was **charged 0.05 h**, so **T4×2 bills at about 1× wall-clock time**, not 2×. |
| `kaggle quota --format json` | GPU/TPU `used`, `remaining`, `total`, `refreshAt`. Usage shows up right after the run. |
| Rate limiting | Normal use is **not** rate limited: 12 calls (`quota` + `kernels status`) in about 35 s all succeeded. **One transient 429 window** at about 21:18 UTC, lasting about 1–2 min, hit `quota` (GetAcceleratorQuotaStatistics) and `kernels output`. The 429 came from `api.kaggle.com`. **Cause unconfirmed.** A research agent was making Kaggle CLI calls at the same time, so a burst is possible, but that's a guess, and a per-endpoint limit or a server-side blip would also explain it. |

**Design consequences:**
1. Route all Kaggle calls through one client with a modest concurrency cap. This avoids bursts and is cheap insurance; it isn't a response to a known strict limit.
2. Poll each running kernel with backoff (30 s, then 60 s, then 300 s).
3. Retry transient errors (429, 5xx) with backoff, and classify them separately from kernel failures. The real bug found here: a naive poller matched "error" in "429 Client Error" and reported a running job as failed.
4. Pin the kernel `docker_image` by digest.
5. Quota accounting can assume roughly 1× wall-clock time for T4×2.

## Housekeeping found

- `~/.kaggle/access_token` has mode `664`, which makes it readable by other local users. Suggest `chmod 600`. Not changed; that's the user's call.
- The spike kernels `hk-spike-cpu` and `hk-spike-gpu` remain as private kernels on the account and can be deleted from the Kaggle UI.
