### Fixed — Memory

- **Protected decisions converge during ordinary sync** — Clients retry offline
  replacements and read the latest effective decision through memory get and
  list. Revocation hides cached legacy projections from memory reads and recall.
