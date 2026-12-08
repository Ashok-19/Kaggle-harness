## 0.1.70

**The strategist starts again when its brief is long.** `claude` used to get its first message as a command-line argument. Linux limits a single argument to 128 KB. Once the strategist's brief grew past that (it now keeps every important forum post), each start failed with "spawn claude: Argument list too long (os error 7)". The harness then retried every hour and posted a loop-error gate each time.

- Every role now gets its first message on stdin, from `prompt.md` in its run folder, so a brief of any size starts.
- `prompt.md` is kept with the run, so you can see exactly what the agent was given.
