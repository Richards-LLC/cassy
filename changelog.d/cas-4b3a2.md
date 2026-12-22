### Fixed — Cloud sync

- **A pull now names the rows it could not save** — Was: when a pulled memory, task, rule or skill could not be written, the pull reported an error without naming the row. Now: the error gives its type and ID, and warns that asking for it again with `cas cloud pull --full` can replace local edits Cloud does not have. This error does not schedule a retry for the failed row.
