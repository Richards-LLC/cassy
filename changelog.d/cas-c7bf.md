### Fixed — Factory

- **A wedged worker cleanup no longer blocks factory reexec** — Was: a
  worker worktree cleanup that never finished stayed an active job forever,
  so `cas factory reexec` refused for 11 hours after `cas update` and the
  daemon kept running the old build. Now: a cleanup unfinished after 10
  minutes is marked failed and stops blocking reexec. Its worker name stays
  reserved while it could still touch the worktree, the next daemon start
  retries it from its saved intent, and the reexec result names every stale
  cleanup it cleared.
- **A daemon behind the installed build recovers at the first failed spawn**
  — Was: when the daemon's build differed from its provisioner's, every queued
  spawn failed at provisioning in turn, each with its own late notice. Now:
  the first such failure drops the remaining queued spawns and sends the
  supervisor one urgent notice that names them. With no live worker the
  daemon re-executes onto the installed build at once; otherwise the notice
  gives the `cas factory reexec` command to run.
