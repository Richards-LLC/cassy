### Fixed — Cloud sync

- **A pull no longer skips a row that could not be saved** — Was: when a disk, lock or database fault stopped one pulled row from being written, the saved sync position still moved past it, and later pulls never asked for it again. Now: the position waits, and the next personal or team pull fetches the row again without duplicating events. A row the database refuses for its own content is kept in `cas cloud conflicts` and does not hold up sync.
