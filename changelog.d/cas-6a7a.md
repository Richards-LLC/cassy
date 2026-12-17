### Fixed — Factory

- **A respawned Codex worker's turns are recorded live under its own id** — Was:
  every respawn of a Codex worker keeps the worker's name, and the turn ledger
  bound each new incarnation to the newest rollout holding a message addressed
  to that name, which was its predecessor's. The new worker's turns were never
  read while it ran, so its refusal, context and idle sensors stayed blind, and
  its predecessor's turns were recorded under its id. Now: a worker rollout
  belongs to the latest registration of that worker made within 10 seconds
  after the rollout started, so each incarnation records only the turns of the
  session it launched, also after a daemon restart.
