### Fixed — Factory

- **Automatic daemon reexec on worker build skew** — Was: after an update left
  a running daemon on an older build than its provisioner, queued spawns failed
  repeatedly, multi-worker cancels could leave `[null]` slots in
  `spawn_completed_workers`, older provisioners without `build_mismatch.json`
  surfaced as ordinary errors, provisioner changes mid-probe dropped the
  incident before its notice, and pre-exec reexec failures left conflicting
  notices. Now: one bounded asynchronous build-skew owner detects both typed
  and older-provisioner build skew, accounts whole multi-worker requests
  without `[null]` slots, survives provisioner changes during probing with at
  most one bounded re-probe, and emits a single blocker notice across
  automatic reexec, pre-exec failure, and adoption rollback.
