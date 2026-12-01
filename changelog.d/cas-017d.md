### Fixed — Factory

- **Disposable database commands require both datasource URLs** — `cas factory db-run` refuses incomplete, mismatched or stale branch files before starting the command, so a missing URL cannot fall back to a production credential.
