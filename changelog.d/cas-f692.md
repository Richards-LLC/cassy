### Fixed — Factory

- **Shutting down a retired worker is a no-op** — Was: `shutdown_workers` on a finished worker whose worktree was being removed could report the main checkout's branch and files as that worker's unsaved work and ask for `force=true`. Now: a retired worker with no worktree is reported as already retired and nothing is queued. A leftover directory that is not its own checkout, or a path that cannot be read, is refused as unknown state, and `force=true` never saves another checkout's files as the worker's.
