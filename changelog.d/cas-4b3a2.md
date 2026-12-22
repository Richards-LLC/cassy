### Fixed — Cloud sync

- **A pull now names the rows it could not save** — Was: when a pulled memory, task, rule or skill could not be written, the pull reported an error without saying which row, and later pulls never asked for it again. Now: the error names the row and says how to get it back without losing local edits, and `cas cloud conflicts` keeps a copy. Cassy does not retry the row.
