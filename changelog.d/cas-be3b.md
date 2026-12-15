### Fixed — Cloud sync

- **Team-only memory queue** — With `cloud.team_only` on, private memories (preferences, private shares) are no longer queued for the personal push, which never runs there. They stay local instead of waiting in `cas cloud queue` forever. Older queued personal rows are kept untouched and stay recoverable.
- **Stale team memory conflicts** — A team memory write that Cloud rejects as `revision_conflict` now heals on the next pull even when the pull cursor is already past the row. Cassy reads this project's team memories once, without moving the pull cursor, rebuilds the queued write from the local memory on Cloud's current revision, and delivers it on the next push. A row Cloud does not return stays parked and is reported as needing reconciliation.
