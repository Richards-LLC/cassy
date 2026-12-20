### Fixed — Factory

- **Rejected reviews identify landed changes** — Cassy used to tell supervisors
  that nothing landed even after a merge. It now names the reviewed target
  commit and calls for a forward repair when the delivery already landed.
