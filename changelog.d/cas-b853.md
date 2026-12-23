### Fixed — Factory

- **Spawn briefs recover after SQLite contention** — A registered worker whose assignment is still open receives its initial brief once the database is available. If the task changes hands in the meantime, the retry skips the previous assignee.
