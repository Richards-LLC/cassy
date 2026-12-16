### Fixed — Factory

- **Idle peers get work** — Was: with two supervisors on one repository, the
  crown holder filled every worker slot while its peer on another machine sat
  at zero workers beside ready work, and nothing prompted either side; the
  peer list showed only "live". Now: the peer list shows each live peer's
  workers, free slots and idle time; the crown holder at its worker limit or
  holding unstaffed ready work is told once per idle episode which peer can
  take a share, and so is a refused worker spawn; the idle non-crown peer is
  woken once per idle episode to ask the holder for a share.
