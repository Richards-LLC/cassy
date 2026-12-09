### Fixed — Factory

- **A worker's status message reaches the supervisor** — Was: a worker's non-blocked `kind=status` message to the supervisor, even one asking for a decision, surfaced at no turn, aged 24 hours and was quarantined unread. Now: it appears once in the next turn's inbox digest line, with the quiet notes already listed there.
