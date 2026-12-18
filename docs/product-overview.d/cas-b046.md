## Core Concepts

- **Self-healing dead-PID merge receipts** — `factory_ci_retry::retry_pending`
  sweeps `<cas_dir>/merge-receipts/*.active` on each daemon poll cycle to
  detect dead-PID `preparing`/`merged` receipts whose `.running` lock is
  released, clears stale `.active` pointers, and either fires pending retries or
  emits one deduplicated supervisor notice. `worktree_merge` admission checks
  target ancestry before recovering dead-PID receipts—starting uncommitted
  retries cleanly in a single call or reconciling already-landed deliveries as
  `COMMITTED` without re-merging—while leaving live-PID / locked receipts
  untouched.
