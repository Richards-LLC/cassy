### Fixed — Factory

- **A worker in a long turn keeps its task** — Was: a task reset or a supervisor
  claim looked only at the last heartbeat, so a worker busy in one long turn
  could lose its task mid-work. Now: a running process counts as alive for
  reset, claim, close, unblock notices and epic handover.
- **Status and the director agree on "stalled"** — Was: `worker_status` and the
  hub called a quiet high-effort worker STALLED while the director, which allows
  it more time, did not; a worker waiting for CI on its own push was called
  stalled too. Now: all of them use the same effort-scaled window, and the CI
  wait is shown with its reminder.
- **An exited process is dead everywhere** — Was: four checks disagreed about an
  exited process that was not yet cleaned up and about process id 0. Now: one
  check answers for all of them.
- **Tool approval needs a known role** — Was: any `CAS_AGENT_ROLE` value, even an
  empty one, auto-approved a permission request. Now: only a worker or
  supervisor role does.
