### Fixed — Fixy sync

- **A Fixy Draft task stays out of `task ready` even with an open blocker** — Was: a Draft-held task that also had an open `blocks` dependency still appeared in `task ready`. Now: the `fixy-draft` hold keeps it out whatever its dependencies say, until sync lifts it.
