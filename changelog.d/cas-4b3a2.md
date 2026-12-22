### Fixed — Cloud sync

- **A pull no longer skips a row that could not be saved** — Was: when a pulled memory, task, rule or skill could not be written, the saved sync position still moved past it, and later pulls never asked for it again. Now: the next personal or team pull asks Cloud for the current version of that row, while everything else keeps syncing. After five failed attempts it is listed in `cas cloud conflicts`.
- **Adding an archived memory no longer reports a failure after saving it** — Was: with Cloud login on, the memory was saved but the command returned "entry not found". Now: it succeeds.
