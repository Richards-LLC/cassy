### Fixed — Factory

- **Auto-recover dead-PID `preparing` merge receipts** — Was: when an MCP
  server backend exited or hot-swapped while holding a `preparing` merge
  receipt, its stale `.active` pointer stalled the landing queue silently and
  wedged manual `worktree_merge` retries behind an `UNKNOWN: merge interrupted`
  replay loop. Now: the daemon's `retry_pending` loop sweeps dead-PID
  `preparing`/`merged` receipts, clears stale `.active` pointers, and fires
  armed retries or emits one deduplicated supervisor notice; `worktree_merge`
  checks target ancestry to start uncommitted retries cleanly in one call or
  reconcile already-landed deliveries as `COMMITTED` without re-merging, while
  leaving live-PID / locked receipts untouched.
