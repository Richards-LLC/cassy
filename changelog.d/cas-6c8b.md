### Fixed — Cloud sync

- **A stale park can reach the merge owner in one sync** — Parked task revision rejections request one full scoped pull even when its cursor already consumed the Cloud row. Sync replays the park and notes over Cloud's current fields, or adopts a close, review or hold for the same delivery and reports it as an applied pull with its status change, then retries the reconciled payload. Different delivery anchors, newer cycles and explicit rework stay visible as conflicts; missing or unreconciled rows keep their task IDs and recovery commands in subsequent pull results.
