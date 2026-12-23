### Fixed — Factory Turn Ledger

- **Starting a detached check counts as work** — Was: a worker turn that started
  a detached `worker-check` was marked idle. Now: the turn records a check when
  the runner recorded the launch. Refused launches, help and log reads still
  don't count.
