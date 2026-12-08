### Fixed — Fixy sync

- **A Fixy Draft held out of ready can no longer be assigned to or started by a factory worker** — Was: sync blocked a Draft item's task and kept it out of ready, but a fresh worker could still be assigned it and start it. Now: assignment and start refuse a task carrying the Draft hold, and the worker is told to move the Fixy item out of Draft and run `cas fixy sync`.
- **Fixy sync recognises a custom Draft or Done status whose ID differs in letter case** — Was: an item status of `S-DRAFT` against a workspace status `s-draft` was not recognised, so sync created an ordinary ready task and did not skip a Done item. Now: custom status IDs compare without regard to letter case.
