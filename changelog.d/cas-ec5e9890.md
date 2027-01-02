### Fixed — Cloud sync

- **Enforced pull collection filters and read-only `--dry-run` preview** — Was:
  `cas cloud pull --tasks-only` and `--entries-only` were silent no-ops and pull
  had no read-only preview before updating local storage. Now: filtered pulls
  request and apply only the selected collection without advancing global
  watermarks, and `cas cloud pull --dry-run` previews diffs, clock differences,
  and planned conflict outcomes in text or JSON without writing SQLite.
