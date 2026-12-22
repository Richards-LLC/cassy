### Fixed — Supervisor startup

- **Supervisors start without the stale-citation search** — Was: every
  supervisor start searched git for code cited by open tasks, which took about
  75 seconds on a large backlog. Now: startup skips that search and `cas doctor`
  still lists tasks citing removed code.
