### Fixed — Memory

- **Duplicate detection respects memory access** — Saving a memory checks only
  recallable entries in the requested scope. Revoked team memories can no longer
  block a save, appear as related memories, trigger a refresh hint, or be changed
  by overlap handling.
