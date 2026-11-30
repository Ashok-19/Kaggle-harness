Adds a discussion watcher. Upgrade if you run 0.1.16 or earlier.

## New: the forum is read continuously (read-only)

- **Every hour the harness checks each competition's forum** for new topics and new comments. This is plain code, with no model.
- **Pinned topics are the host's channel.** Only the host can pin, so a new pinned topic, or new comments on one, pings you right away with a link.
- **A cheap model turns new posts into a small database of claims.** Haiku reads only the comments it hasn't seen (short comments, code blocks and links removed) and records:
  - rule clarifications;
  - data issues (leaks, label errors);
  - CV and LB insights;
  - techniques with their reported scores;
  - dead ends;
  - tools worth a look.
  It runs a few times a day, more often near the deadline.
- **Strategist and researcher briefs get a short "From discussions" block**, and the auditor gets the reported data issues. A rule clarification or data issue of top importance notifies you. Every claim is labelled unverified, and nothing becomes an idea or a plan change on its own.
- **Read-only by construction.** The Kaggle CLI allowlist permits only listing and showing topics, so no agent can post, comment or vote. The digesting model has no Kaggle access and only one tool, which records claims and is checked by the harness.

## Fixed

- **Reading a discussion now includes its opening post.** The CLI's JSON output leaves the post out, so `kaggle_read` showed only the comments. Write-ups are fixed too.
- **Discussion text reaching a worker is fenced as untrusted data.**

## Install

```bash
sudo apt install ./kaggle-harness_0.1.17_amd64.deb
```

The sha256 checksum is in `kaggle-harness_0.1.17_amd64.deb.sha256`.
