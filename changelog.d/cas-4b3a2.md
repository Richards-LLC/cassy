### Fixed — Cloud sync

- **A pull no longer skips a row that could not be saved** — Was: when a pulled memory, task, rule or skill could not be written, the saved sync position still moved past it, and later pulls never asked for it again. Now: the next personal or team pull asks Cloud for the current version of that row, while everything else keeps syncing. After five failed attempts it is listed in `cas cloud conflicts`.
- **Team sync no longer reports an archived memory as failed after saving it** — Was: a new archived memory pulled by the MCP team sync was saved but reported as "entry not found". Now: it is saved without an error.
