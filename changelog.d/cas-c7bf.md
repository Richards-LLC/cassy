### Fixed — Factory

- **A wedged worker cleanup no longer blocks factory reexec** — Was: a
  worker worktree cleanup that never finished stayed an active job forever,
  so `cas factory reexec` refused for 11 hours after `cas update` and the
  daemon kept running the old build. A recycle queued behind that cleanup
  waited forever too. Now: a cleanup unfinished after 10 minutes is marked
  failed, frees its worker name and stops blocking reexec. Until it finishes,
  a spawn, respawn or recycle that reuses that name fails at once instead of
  waiting. The next daemon start retries the cleanup from its saved intent,
  and the reexec result names every stale cleanup it cleared.
- **A daemon behind its install recovers at the first failed spawn** — Was:
  when the daemon's build differed from its provisioner's, every queued spawn
  failed at provisioning in turn, each with its own late notice that did not
  wake the supervisor. Now: the provisioner reports the mismatch as its own
  error type. The first one drops the remaining queued spawns and sends the
  supervisor one notice that names them and wakes an idle supervisor. Later
  spawns are refused without provisioning until the installed `cas` changes.
  With no live worker the daemon re-executes onto the installed build at
  once. Its build check gives up after 5 seconds and never blocks the
  daemon. Otherwise the notice gives the `cas factory reexec` command to run.
- **Reexec no longer drops spawn requests already taken from the queue** — Was:
  a reexec could start while spawn requests it had just taken from the
  queue were still waiting to start, and the new daemon never saw them. Now:
  a manual reexec refuses and names those requests. The automatic reexec
  cancels them and tells the supervisor to re-issue them.
