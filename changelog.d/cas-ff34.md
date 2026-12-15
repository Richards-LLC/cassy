### Fixed — Factory

- **Worker assignments during recycle and startup** — Recycling a worker during its first minute could report a boot failure while the replacement was starting. The daemon now retires the old boot check after a successful stop and keeps the ordered queue for the replacement. Brief SQLite contention gets one bounded retry when binding a queue or delivering the assignment brief.
