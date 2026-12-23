### Fixed — Factory Turn Ledger

- **Starting a detached check counts as work** — Was: a worker turn that started
  a detached `worker-check` was marked idle. Now: the runner records each launch
  once its process starts, and the turn it falls in records a check. Refused or
  failed launches, foreground runs, help and log reads don't count.
