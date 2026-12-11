### Fixed — Scorecard

- **Faster read-only reports** — Scorecard reports decode quality history once. Offline reports read SQLite without running migrations or changing its journal mode.
