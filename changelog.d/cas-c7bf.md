### Fixed — Factory

- **A wedged worker cleanup no longer blocks factory reexec** — Was: a
  worker worktree cleanup that never finished stayed an active job forever,
  so `cas factory reexec` refused for 11 hours after `cas update` and the
  daemon kept running the old build. A recycle queued behind that cleanup
  waited forever too. Now: a cleanup unfinished after 10 minutes is marked
  failed, frees its worker name and stops blocking reexec. Until it finishes,
  a spawn, respawn or recycle that reuses that name fails at once instead of
  waiting. The next daemon start retries the cleanup from its saved intent,
  and the reexec result names every stale cleanup it cleared. Reexec also
  refuses, naming the request ids, while the daemon holds spawn requests it
  took from the queue but has not processed yet; retry once they are.
