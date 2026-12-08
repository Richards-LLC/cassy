### Fixed — CLI errors

- **Error suggestions name commands that exist** — Was: a not-found, bad-status or dependency-cycle error told you to run `cas search`, `cas show`, `cas task list`, `cas task dep tree` and other CLI commands that do not exist, and the doc-identifier lint skipped single-quoted recipes in runtime strings so it never noticed. Now: each suggestion names the real `mcp__cas__*` call, and the lint checks quoted `'cas …'` recipes in runtime strings too.
