### Fixed — Cloud sync

- **A stale park can reach the merge owner in one sync** — Parked task revision rejections request one full scoped pull even when its cursor already consumed the Cloud row. Sync rebuilds and retries the parked payload after merging foreign notes. Competing close, cancellation or rework decisions stay visible as conflicts; a missing or unreconciled row keeps its task ID and recovery commands in subsequent pull results.
