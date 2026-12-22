### Fixed — Cloud sync

- **A pull no longer skips a row that could not be saved** — Was: when one pulled row could not be written, the saved sync position still moved past it, and later pulls never asked for it again. Now: that row is kept and tried again on the next personal or team pull, while everything else keeps syncing. After five failed attempts it moves to `cas cloud conflicts`.
- **A late dependency delete no longer removes a newer dependency** — Was: a pulled delete removed the local dependency even if you had recreated it since. Now: the newer one stays.
